use crate::{backend_paths, capture_protocol::Source, native_event_job, ui_design};
use gpui::prelude::*;
use gpui::{
    Context, ElementId, FocusHandle, FontWeight, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Render, Role, StatefulInteractiveElement, Window,
    canvas, div, px, relative, rgb,
};
use prophesee_events::importer::{
    MAX_DISPLAYED_EVENTS_PER_POLARITY, MAX_DISPLAYED_TRIGGER_EDGES, OVERVIEW_STRIDE,
};
use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

pub const SENSOR_TIME_END_EXCLUSIVE_MAX: u128 = 1_u128 << 64;
pub const MAX_SENSOR_COORDINATE: u32 = 1 << 16;
pub const MAX_SENSOR_PIXELS: u64 = 64_000_000;
pub const MAX_STATE_SENSOR_PIXELS: u64 = 2_097_152;
pub const MAX_FILTER_STATE_BYTES: u64 = 48 * 1024 * 1024;
pub const MAX_NEIGHBOR_RADIUS: u8 = 4;
pub const MAX_FILTER_COUNT: usize = 5;
pub const MAX_OUTSTANDING_REQUESTS: usize = 1;

#[derive(Clone, Copy, Default)]
struct TimelineTrackGeometry {
    left: f32,
    width: f32,
}

impl TimelineTrackGeometry {
    fn fraction(self, x: f32) -> Result<f32, ReplayControllerError> {
        if !self.left.is_finite() || !self.width.is_finite() || self.width <= 0.0 || !x.is_finite()
        {
            return Err(ReplayControllerError::InvalidParameters(
                "The replay timeline has no usable layout bounds.".into(),
            ));
        }
        Ok(((x - self.left) / self.width).clamp(0.0, 1.0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReplaySessionGeneration(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReplayRequestId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorTimeRange {
    pub start_us: u64,
    pub end_us_exclusive: u128,
}

impl SensorTimeRange {
    pub fn new(start_us: u64, end_us_exclusive: u128) -> Result<Self, ReplayControllerError> {
        if end_us_exclusive > SENSOR_TIME_END_EXCLUSIVE_MAX
            || end_us_exclusive <= u128::from(start_us)
        {
            return Err(ReplayControllerError::InvalidRange(
                "Sensor-time ranges are half-open [start_us, end_us_exclusive), non-empty, and bounded by 2^64 microseconds.".into(),
            ));
        }
        Ok(Self {
            start_us,
            end_us_exclusive,
        })
    }

    #[cfg(test)]
    pub fn contains(self, sensor_time_us: u64) -> bool {
        sensor_time_us >= self.start_us && u128::from(sensor_time_us) < self.end_us_exclusive
    }

    #[cfg(test)]
    pub fn contains_boundary(self, sensor_time_us: u128) -> bool {
        sensor_time_us >= u128::from(self.start_us) && sensor_time_us <= self.end_us_exclusive
    }

    pub fn includes(self, other: Self) -> bool {
        u128::from(other.start_us) >= u128::from(self.start_us)
            && other.end_us_exclusive <= self.end_us_exclusive
    }

    #[cfg(test)]
    pub fn last_sensor_time_us(self) -> u64 {
        (self.end_us_exclusive - 1) as u64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorTimeBounds {
    pub start_us: u64,
    pub end_us_inclusive: u64,
}

impl SensorTimeBounds {
    pub fn new(start_us: u64, end_us_inclusive: u64) -> Result<Self, ReplayControllerError> {
        if end_us_inclusive < start_us {
            return Err(ReplayControllerError::InvalidRange(
                "Inclusive replay sensor-time bounds must be ordered.".into(),
            ));
        }
        Ok(Self {
            start_us,
            end_us_inclusive,
        })
    }

    pub fn contains(self, sensor_time_us: u64) -> bool {
        sensor_time_us >= self.start_us && sensor_time_us <= self.end_us_inclusive
    }

    pub fn contains_boundary(self, sensor_time_us: u128) -> bool {
        sensor_time_us >= u128::from(self.start_us) && sensor_time_us <= self.end_us_exclusive()
    }

    pub fn end_us_exclusive(self) -> u128 {
        u128::from(self.end_us_inclusive) + 1
    }

    pub fn span_us(self) -> u128 {
        u128::from(self.end_us_inclusive) - u128::from(self.start_us)
    }

    pub fn elapsed_us(self, sensor_time_us: u64) -> u128 {
        self.elapsed_boundary_us(u128::from(sensor_time_us))
    }

    pub fn elapsed_boundary_us(self, sensor_time_us: u128) -> u128 {
        sensor_time_us.saturating_sub(u128::from(self.start_us))
    }

    pub fn fraction_at(self, sensor_time_us: u128) -> f64 {
        let start_us = u128::from(self.start_us);
        let span_us = self.span_us();
        if span_us == 0 {
            return if sensor_time_us > start_us { 1.0 } else { 0.0 };
        }
        sensor_time_us.saturating_sub(start_us).min(span_us) as f64 / span_us as f64
    }

    pub fn sensor_time_at_fraction(self, fraction: f32) -> Result<u64, ReplayControllerError> {
        if !fraction.is_finite() {
            return Err(ReplayControllerError::InvalidParameters(
                "The replay timeline position must be finite.".into(),
            ));
        }
        let fraction = f64::from(fraction.clamp(0.0, 1.0));
        let offset_us = (self.span_us() as f64 * fraction).round() as u128;
        Ok((u128::from(self.start_us) + offset_us).min(u128::from(self.end_us_inclusive)) as u64)
    }

    pub fn as_exclusive_range(self) -> SensorTimeRange {
        SensorTimeRange {
            start_us: self.start_us,
            end_us_exclusive: self.end_us_exclusive(),
        }
    }

    pub fn includes(self, range: SensorTimeRange) -> bool {
        u128::from(range.start_us) >= u128::from(self.start_us)
            && range.end_us_exclusive <= self.end_us_exclusive()
    }

    pub fn last_sensor_time_us(self) -> u64 {
        self.end_us_inclusive
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorGeometry {
    pub width: u32,
    pub height: u32,
}

impl SensorGeometry {
    pub fn validate(self) -> Result<Self, ReplayControllerError> {
        if self.width == 0
            || self.height == 0
            || self.width > MAX_SENSOR_COORDINATE
            || self.height > MAX_SENSOR_COORDINATE
            || u64::from(self.width) * u64::from(self.height) > MAX_SENSOR_PIXELS
        {
            return Err(ReplayControllerError::InvalidParameters(
                "Sensor geometry exceeds the published 16-bit coordinate or 64-million-pixel bound.".into(),
            ));
        }
        Ok(self)
    }

    pub fn pixel_count(self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemporalRangeFilter {
    pub start_us: u64,
    pub end_us_exclusive: u128,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpatialROIFilter {
    pub x_min: u32,
    pub y_min: u32,
    pub x_max_exclusive: u32,
    pub y_max_exclusive: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolarityFilter {
    pub include_on: bool,
    pub include_off: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PerPixelRefractoryFilter {
    pub refractory_us: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpatiotemporalNeighborFilter {
    pub time_window_us: u64,
    pub radius_px: u8,
    pub min_neighbors: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayFilterSpec {
    TemporalRange(TemporalRangeFilter),
    SpatialRoi(SpatialROIFilter),
    Polarity(PolarityFilter),
    PerPixelRefractory(PerPixelRefractoryFilter),
    SpatiotemporalNeighbor(SpatiotemporalNeighborFilter),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplayFilterChain {
    pub filters: Vec<ReplayFilterSpec>,
}

impl ReplayFilterChain {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn validate(
        &self,
        sensor_time_range: SensorTimeRange,
        geometry: SensorGeometry,
    ) -> Result<(), ReplayControllerError> {
        geometry.validate()?;
        if self.filters.len() > MAX_FILTER_COUNT {
            return Err(ReplayControllerError::InvalidParameters(format!(
                "At most {MAX_FILTER_COUNT} distinct filters are supported."
            )));
        }
        let mut seen = [false; MAX_FILTER_COUNT];
        let mut has_temporal_state = false;
        for filter in &self.filters {
            let kind = filter.kind();
            let index = kind.index();
            if seen[index] {
                return Err(ReplayControllerError::InvalidParameters(format!(
                    "{} may appear only once in the ordered filter chain.",
                    kind.label()
                )));
            }
            seen[index] = true;
            match filter {
                ReplayFilterSpec::TemporalRange(filter) => {
                    let range = SensorTimeRange::new(filter.start_us, filter.end_us_exclusive)?;
                    if !sensor_time_range.includes(range) {
                        return Err(ReplayControllerError::InvalidRange(
                            "The temporal filter must remain within the actual replay sensor-time bounds.".into(),
                        ));
                    }
                }
                ReplayFilterSpec::SpatialRoi(filter) => {
                    if filter.x_min >= filter.x_max_exclusive
                        || filter.y_min >= filter.y_max_exclusive
                        || filter.x_max_exclusive > geometry.width
                        || filter.y_max_exclusive > geometry.height
                    {
                        return Err(ReplayControllerError::InvalidParameters(
                            "The half-open spatial ROI must have positive area and stay within the reported sensor geometry.".into(),
                        ));
                    }
                }
                ReplayFilterSpec::Polarity(_) => {}
                ReplayFilterSpec::PerPixelRefractory(filter) => {
                    if filter.refractory_us == 0 {
                        return Err(ReplayControllerError::InvalidParameters(
                            "Per-pixel refractory duration must be at least 1 microsecond.".into(),
                        ));
                    }
                    has_temporal_state = true;
                }
                ReplayFilterSpec::SpatiotemporalNeighbor(filter) => {
                    if filter.time_window_us == 0
                        || !(1..=MAX_NEIGHBOR_RADIUS).contains(&filter.radius_px)
                    {
                        return Err(ReplayControllerError::InvalidParameters(format!(
                            "Neighbor time window must be positive and radius must be 1–{MAX_NEIGHBOR_RADIUS} pixels."
                        )));
                    }
                    let radius = u64::from(filter.radius_px);
                    let neighbor_limit = (2 * radius + 1).pow(2) - 1;
                    if filter.min_neighbors == 0 || u64::from(filter.min_neighbors) > neighbor_limit
                    {
                        return Err(ReplayControllerError::InvalidParameters(format!(
                            "Minimum neighbors must be 1–{neighbor_limit} for a {}-pixel radius.",
                            filter.radius_px
                        )));
                    }
                    has_temporal_state = true;
                }
            }
        }
        if has_temporal_state {
            if geometry.pixel_count() > MAX_STATE_SENSOR_PIXELS {
                return Err(ReplayControllerError::InvalidParameters(format!(
                    "Temporal filters are bounded to {MAX_STATE_SENSOR_PIXELS} sensor pixels."
                )));
            }
            let state_bytes = geometry.pixel_count()
                * 9
                * u64::from(
                    self.filters
                        .iter()
                        .filter(|filter| {
                            matches!(
                                filter,
                                ReplayFilterSpec::PerPixelRefractory(_)
                                    | ReplayFilterSpec::SpatiotemporalNeighbor(_)
                            )
                        })
                        .count() as u32,
                );
            if state_bytes > MAX_FILTER_STATE_BYTES {
                return Err(ReplayControllerError::InvalidParameters(format!(
                    "Temporal filter state exceeds the {MAX_FILTER_STATE_BYTES}-byte published budget."
                )));
            }
        }
        Ok(())
    }

    pub fn kind_order(&self) -> Vec<ReplayFilterKind> {
        self.filters.iter().map(ReplayFilterSpec::kind).collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayFilterKind {
    TemporalRange,
    SpatialRoi,
    Polarity,
    PerPixelRefractory,
    SpatiotemporalNeighbor,
}

impl ReplayFilterKind {
    fn index(self) -> usize {
        match self {
            Self::TemporalRange => 0,
            Self::SpatialRoi => 1,
            Self::Polarity => 2,
            Self::PerPixelRefractory => 3,
            Self::SpatiotemporalNeighbor => 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::TemporalRange => "Temporal range",
            Self::SpatialRoi => "Spatial ROI",
            Self::Polarity => "Polarity",
            Self::PerPixelRefractory => "Per-pixel refractory",
            Self::SpatiotemporalNeighbor => "Spatiotemporal neighbor",
        }
    }

    fn add_element_id(self) -> &'static str {
        match self {
            Self::TemporalRange => "replay-filter-add-temporal-range",
            Self::SpatialRoi => "replay-filter-add-roi",
            Self::Polarity => "replay-filter-add-polarity",
            Self::PerPixelRefractory => "replay-filter-add-refractory",
            Self::SpatiotemporalNeighbor => "replay-filter-add-neighbor",
        }
    }
}

impl ReplayFilterSpec {
    pub fn kind(&self) -> ReplayFilterKind {
        match self {
            Self::TemporalRange(_) => ReplayFilterKind::TemporalRange,
            Self::SpatialRoi(_) => ReplayFilterKind::SpatialRoi,
            Self::Polarity(_) => ReplayFilterKind::Polarity,
            Self::PerPixelRefractory(_) => ReplayFilterKind::PerPixelRefractory,
            Self::SpatiotemporalNeighbor(_) => ReplayFilterKind::SpatiotemporalNeighbor,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayFilterStageCounts {
    pub filter: ReplayFilterKind,
    pub input_count: u64,
    pub retained_count: u64,
    pub rejected_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayFilterCounts {
    pub input_count: u64,
    pub retained_count: u64,
    pub rejected_count: u64,
    pub stages: Vec<ReplayFilterStageCounts>,
}

impl ReplayFilterCounts {
    fn validate(&self, chain: &ReplayFilterChain) -> Result<(), ReplayControllerError> {
        if self.input_count.checked_sub(self.retained_count) != Some(self.rejected_count)
            || self.stages.len() != chain.filters.len()
        {
            return Err(ReplayControllerError::InvalidSnapshot(
                "Filter rejection totals do not reconcile with retained counts or the active chain.".into(),
            ));
        }
        let mut expected_input = self.input_count;
        let mut stage_rejected = 0_u64;
        for (stage, filter) in self.stages.iter().zip(&chain.filters) {
            if stage.filter != filter.kind()
                || stage.input_count != expected_input
                || stage.input_count.checked_sub(stage.retained_count) != Some(stage.rejected_count)
            {
                return Err(ReplayControllerError::InvalidSnapshot(
                    "Per-filter input, retained, rejected, or order values do not reconcile."
                        .into(),
                ));
            }
            expected_input = stage.retained_count;
            stage_rejected = stage_rejected
                .checked_add(stage.rejected_count)
                .ok_or_else(|| {
                    ReplayControllerError::InvalidSnapshot(
                        "Per-filter rejection count overflowed.".into(),
                    )
                })?;
        }
        if expected_input != self.retained_count || stage_rejected != self.rejected_count {
            return Err(ReplayControllerError::InvalidSnapshot(
                "Per-filter rejection counts do not sum to the total result.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayTimelineDescriptor {
    pub source_path: PathBuf,
    pub sensor_time_range: SensorTimeBounds,
    pub cursor_us: u64,
    pub playing: bool,
    pub in_point_us: Option<u64>,
    pub out_point_us_exclusive: Option<u128>,
    pub previous_step_target_us: Option<u64>,
    pub next_step_target_us: Option<u64>,
    pub geometry: SensorGeometry,
}

impl ReplayTimelineDescriptor {
    pub fn selection(&self) -> Result<Option<SensorTimeRange>, ReplayControllerError> {
        match (self.in_point_us, self.out_point_us_exclusive) {
            (Some(start_us), Some(end_us_exclusive)) => {
                let range = SensorTimeRange::new(start_us, end_us_exclusive)?;
                if !self.sensor_time_range.includes(range) {
                    return Err(ReplayControllerError::InvalidRange(
                        "The selected half-open range must remain inside the actual replay sensor-time bounds.".into(),
                    ));
                }
                Ok(Some(range))
            }
            (None, None) => Ok(None),
            _ => Ok(None),
        }
    }

    pub fn validate(&self) -> Result<(), ReplayControllerError> {
        SensorTimeBounds::new(
            self.sensor_time_range.start_us,
            self.sensor_time_range.end_us_inclusive,
        )?;
        self.geometry.validate()?;
        if self.source_path.as_os_str().is_empty()
            || !self.sensor_time_range.contains(self.cursor_us)
            || self
                .in_point_us
                .is_some_and(|time| !self.sensor_time_range.contains(time))
            || self
                .out_point_us_exclusive
                .is_some_and(|time| !self.sensor_time_range.contains_boundary(time))
            || self.previous_step_target_us.is_some_and(|time| {
                !self.sensor_time_range.contains(time) || time >= self.cursor_us
            })
            || self.next_step_target_us.is_some_and(|time| {
                !self.sensor_time_range.contains(time) || time <= self.cursor_us
            })
        {
            return Err(ReplayControllerError::InvalidSnapshot(
                "Replay timeline metadata is incomplete or falls outside the reported sensor-time bounds.".into(),
            ));
        }
        self.selection()?;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayAnalysisSnapshot {
    pub timeline: ReplayTimelineDescriptor,
    pub filters: ReplayFilterChain,
    pub filters_bypassed: bool,
    pub filter_counts: Option<ReplayFilterCounts>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayAnalysisReady {
    pub generation: ReplaySessionGeneration,
    pub snapshot: ReplayAnalysisSnapshot,
}

impl ReplayAnalysisSnapshot {
    pub fn validate(&self) -> Result<(), ReplayControllerError> {
        self.timeline.validate()?;
        self.filters.validate(
            self.timeline.sensor_time_range.as_exclusive_range(),
            self.timeline.geometry,
        )?;
        if let Some(counts) = &self.filter_counts {
            counts.validate(&self.filters)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipExportMode {
    OriginalEvents,
    FilteredDerived,
}

impl ClipExportMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::OriginalEvents => "Original events",
            Self::FilteredDerived => "Filtered derived",
        }
    }

    pub fn producer_clip_type(self) -> &'static str {
        match self {
            Self::OriginalEvents => "original_unfiltered",
            Self::FilteredDerived => "derived_filtered",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipInputIdentity {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
    pub size_bytes: u64,
    pub modified_ns: u64,
    pub capture_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipExportProgress {
    pub input_events: u64,
    pub input_triggers: u64,
    pub selected_events: u64,
    pub selected_triggers: u64,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
}

impl ClipExportProgress {
    fn is_valid_after(&self, previous: Option<&Self>) -> bool {
        let previous = previous.cloned().unwrap_or_default();
        self.selected_events <= self.input_events
            && self.selected_triggers <= self.input_triggers
            && self.input_events >= previous.input_events
            && self.input_triggers >= previous.input_triggers
            && self.selected_events >= previous.selected_events
            && self.selected_triggers >= previous.selected_triggers
            && self.decoded_sensor_bytes >= previous.decoded_sensor_bytes
            && self.output_payload_bytes >= previous.output_payload_bytes
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayAnalysisProgressEvent {
    pub generation: ReplaySessionGeneration,
    pub request_id: ReplayRequestId,
    pub progress: ClipExportProgress,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayExportCancelRequest {
    pub generation: ReplaySessionGeneration,
    pub export_request_id: ReplayRequestId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipExportReceipt {
    pub input_identity: ClipInputIdentity,
    pub output_path: PathBuf,
    pub start_sensor_time_us: u64,
    pub end_sensor_time_us_exclusive: u128,
    pub clip_type: ClipExportMode,
    pub events_written: u64,
    pub triggers_written: u64,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
    pub output_file_bytes: u64,
    pub applied_filters_json: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayOperation {
    SetPlayback {
        playing: bool,
    },
    Seek {
        sensor_time_us: u64,
        reset_temporal_state: bool,
    },
    StepBackward {
        from_sensor_time_us: u64,
        to_sensor_time_us: u64,
        reset_temporal_state: bool,
    },
    StepForward {
        from_sensor_time_us: u64,
        to_sensor_time_us: u64,
        reset_temporal_state: bool,
    },
    SetInPoint {
        sensor_time_us: u64,
    },
    SetOutPoint {
        end_us_exclusive: u128,
    },
    SetRange {
        range: SensorTimeRange,
    },
    SetFilters {
        filters: ReplayFilterChain,
        preserve_original_events: bool,
        reset_temporal_state: bool,
    },
    SetBypass {
        bypassed: bool,
        preserve_original_events: bool,
        reset_temporal_state: bool,
    },
    ResetFilters {
        preserve_original_events: bool,
        reset_temporal_state: bool,
    },
    ExportClip {
        range: SensorTimeRange,
        mode: ClipExportMode,
        filter_specs: ReplayFilterChain,
        output_path: PathBuf,
        source_generation: ReplaySessionGeneration,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayAnalysisRequest {
    pub generation: ReplaySessionGeneration,
    pub request_id: ReplayRequestId,
    pub input_path: PathBuf,
    pub operation: ReplayOperation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayAnalysisOutcome {
    Applied {
        snapshot: ReplayAnalysisSnapshot,
        temporal_state_reset: bool,
    },
    Rejected(String),
    Exported(ClipExportReceipt),
    ExportFailed(String),
    ExportCancelled(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayAnalysisResult {
    pub generation: ReplaySessionGeneration,
    pub request_id: ReplayRequestId,
    pub outcome: ReplayAnalysisOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayControllerError {
    ReplayOnly,
    LiveSessionLocked,
    LiveRecordingLocked,
    TransportUnavailable,
    RequestPending,
    NoTimeline,
    InvalidRange(String),
    InvalidParameters(String),
    InvalidSnapshot(String),
    NoSelection,
    NoChanges,
    NoExportPending,
    RequestSequenceExhausted,
}

impl std::fmt::Display for ReplayControllerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReplayOnly => write!(
                formatter,
                "Replay analysis is available only for replay sources."
            ),
            Self::LiveSessionLocked => write!(
                formatter,
                "Replay analysis is locked while a live capture session is active."
            ),
            Self::LiveRecordingLocked => write!(
                formatter,
                "Replay analysis is locked during live recording."
            ),
            Self::TransportUnavailable => write!(
                formatter,
                "Replay analysis transport is not connected; requests are not sent."
            ),
            Self::RequestPending => write!(
                formatter,
                "Waiting for the pending replay-analysis acknowledgement."
            ),
            Self::NoTimeline => {
                write!(formatter, "No validated sensor-time timeline is available.")
            }
            Self::InvalidRange(message)
            | Self::InvalidParameters(message)
            | Self::InvalidSnapshot(message) => formatter.write_str(message),
            Self::NoSelection => write!(
                formatter,
                "Select both in and out points before exporting a clip."
            ),
            Self::NoChanges => write!(formatter, "The filter draft has no unapplied changes."),
            Self::NoExportPending => write!(formatter, "No clip export is awaiting cancellation."),
            Self::RequestSequenceExhausted => write!(
                formatter,
                "Replay request correlation IDs are exhausted for this session."
            ),
        }
    }
}

impl std::error::Error for ReplayControllerError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayHostContext {
    pub source: Source,
    pub live_session_active: bool,
    pub live_recording_active: bool,
    pub replay_session_active: bool,
    pub source_generation: Option<u64>,
    pub replay_analysis_error: Option<String>,
    pub export_directory: PathBuf,
    pub recording_active: bool,
}

impl Default for ReplayHostContext {
    fn default() -> Self {
        Self {
            source: Source::Camera,
            live_session_active: false,
            live_recording_active: false,
            replay_session_active: false,
            source_generation: None,
            replay_analysis_error: None,
            export_directory: PathBuf::new(),
            recording_active: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayTransportGate {
    ReplayOnly,
    LiveSession,
    LiveRecording,
    Inactive,
    Connecting,
    Failed,
    Connected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DispatchState {
    QueuedForAdapter,
    AwaitingResult,
}

#[derive(Clone, Debug)]
struct PendingRequest {
    request: ReplayAnalysisRequest,
    dispatch_state: DispatchState,
}

#[derive(Clone, Debug)]
struct ScrubSeekWait {
    request_id: ReplayRequestId,
    target_us: u64,
    painted_after_sequence: u64,
    result_accepted: bool,
    target_frame_painted: bool,
    requested_at: Instant,
}

#[derive(Clone, Debug)]
struct ScrubSession {
    initial_us: u64,
    target_us: u64,
    resume_playback: bool,
    released: bool,
    waiting_for_paint: Option<ScrubSeekWait>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepDirection {
    Backward,
    Forward,
}

#[derive(Clone, Debug, Default)]
pub struct ReplayAnalysisController {
    host: ReplayHostContext,
    connected: Option<(ReplaySessionGeneration, ReplayAnalysisSnapshot)>,
    draft_filters: Option<ReplayFilterChain>,
    pending: Option<PendingRequest>,
    outbox: Vec<ReplayAnalysisRequest>,
    export_cancel_requests: Vec<ReplayExportCancelRequest>,
    export_progress: Option<ClipExportProgress>,
    export_cancel_requested: bool,
    next_request_id: u64,
    scrubbing: Option<ScrubSession>,
    scrub_paint_wait: Option<ScrubSeekWait>,
    step_after_pause: Option<StepDirection>,
    last_painted_preview_sequence: Option<u64>,
    painted_cursor_us: Option<u64>,
    last_scrub_paint_latency: Option<Duration>,
    filters_dirty: bool,
    last_message: Option<String>,
}

impl ReplayAnalysisController {
    pub fn host_context(&self) -> ReplayHostContext {
        self.host.clone()
    }

    pub fn gate(&self) -> ReplayTransportGate {
        if self.host.source != Source::Replay {
            ReplayTransportGate::ReplayOnly
        } else if self.host.live_session_active {
            ReplayTransportGate::LiveSession
        } else if self.host.live_recording_active {
            ReplayTransportGate::LiveRecording
        } else if self.host.replay_analysis_error.is_some() {
            ReplayTransportGate::Failed
        } else if !self.host.replay_session_active {
            ReplayTransportGate::Inactive
        } else if self.connected.is_none() {
            ReplayTransportGate::Connecting
        } else {
            ReplayTransportGate::Connected
        }
    }

    pub fn can_interact(&self) -> bool {
        self.gate() == ReplayTransportGate::Connected
    }

    pub fn can_edit_filters(&self) -> bool {
        self.can_interact() && self.pending.is_none()
    }

    pub fn pending_request(&self) -> Option<&ReplayAnalysisRequest> {
        self.pending.as_ref().map(|pending| &pending.request)
    }

    pub fn export_progress(&self) -> Option<&ClipExportProgress> {
        self.export_progress.as_ref()
    }

    pub fn export_cancel_requested(&self) -> bool {
        self.export_cancel_requested
    }

    pub fn can_cancel_export(&self) -> bool {
        self.can_interact()
            && !self.export_cancel_requested
            && self.pending.as_ref().is_some_and(|pending| {
                matches!(
                    &pending.request.operation,
                    ReplayOperation::ExportClip { .. }
                ) && pending.dispatch_state == DispatchState::AwaitingResult
            })
    }

    pub fn pending_dispatch_state(&self) -> Option<&'static str> {
        self.pending
            .as_ref()
            .map(|pending| match pending.dispatch_state {
                DispatchState::QueuedForAdapter => "queued for replay adapter",
                DispatchState::AwaitingResult => "awaiting replay backend acknowledgement",
            })
    }

    pub fn snapshot(&self) -> Option<&ReplayAnalysisSnapshot> {
        self.connected.as_ref().map(|(_, snapshot)| snapshot)
    }

    pub fn displayed_cursor_us(&self) -> Option<u64> {
        let timeline = &self.snapshot()?.timeline;
        self.scrub_target_us()
            .or_else(|| timeline.playing.then_some(self.painted_cursor_us).flatten())
            .or(Some(timeline.cursor_us))
    }

    pub fn draft_filters(&self) -> Option<&ReplayFilterChain> {
        self.draft_filters.as_ref()
    }

    pub fn filters_dirty(&self) -> bool {
        self.filters_dirty
    }

    pub fn last_message(&self) -> Option<&str> {
        self.last_message.as_deref()
    }

    pub fn set_host_context(&mut self, host: ReplayHostContext) {
        if host != self.host {
            let source_changed = host.source != self.host.source;
            let generation_changed = host.source_generation != self.host.source_generation;
            let source_locked = host.source != Source::Replay
                || host.live_session_active
                || host.live_recording_active;
            let replay_unavailable = host.source == Source::Replay
                && (!host.replay_session_active || host.replay_analysis_error.is_some());
            self.host = host;
            self.scrubbing = None;
            self.scrub_paint_wait = None;
            self.step_after_pause = None;
            if source_changed || generation_changed {
                self.last_painted_preview_sequence = None;
                self.painted_cursor_us = None;
                self.last_scrub_paint_latency = None;
            }
            if source_changed || generation_changed || replay_unavailable {
                self.connected = None;
                self.draft_filters = None;
                self.pending = None;
                self.outbox.clear();
                self.export_cancel_requests.clear();
                self.export_progress = None;
                self.export_cancel_requested = false;
                self.filters_dirty = false;
                self.last_message = None;
            } else if source_locked {
                self.pending = None;
                self.outbox.clear();
                self.export_cancel_requests.clear();
                self.export_progress = None;
                self.export_cancel_requested = false;
                self.filters_dirty = self
                    .connected
                    .as_ref()
                    .zip(self.draft_filters.as_ref())
                    .is_some_and(|((_, snapshot), draft)| snapshot.filters != *draft);
            }
        }
    }

    pub fn accept_timeline(
        &mut self,
        generation: ReplaySessionGeneration,
        snapshot: ReplayAnalysisSnapshot,
    ) -> Result<bool, ReplayControllerError> {
        self.ensure_source_context()?;
        snapshot.validate()?;
        if let Some((current_generation, _)) = self.connected.as_ref() {
            if generation < *current_generation {
                return Ok(false);
            }
            if generation == *current_generation {
                let same_source = snapshot.timeline.source_path
                    == self.connected.as_ref().unwrap().1.timeline.source_path;
                if !same_source {
                    return Err(ReplayControllerError::InvalidSnapshot(
                        "A replay source path cannot change within one session generation.".into(),
                    ));
                }
                let preserve_dirty_draft = self.filters_dirty;
                let applied_filters = snapshot.filters.clone();
                self.connected = Some((generation, snapshot));
                if !preserve_dirty_draft {
                    self.draft_filters = Some(applied_filters);
                }
                self.last_message = None;
                return Ok(true);
            }
        }
        self.connected = Some((generation, snapshot.clone()));
        self.draft_filters = Some(snapshot.filters);
        self.pending = None;
        self.step_after_pause = None;
        self.outbox.clear();
        self.export_cancel_requests.clear();
        self.export_progress = None;
        self.export_cancel_requested = false;
        self.next_request_id = 0;
        self.scrubbing = None;
        self.scrub_paint_wait = None;
        self.last_painted_preview_sequence = None;
        self.painted_cursor_us = None;
        self.last_scrub_paint_latency = None;
        self.filters_dirty = false;
        self.last_message = None;
        Ok(true)
    }

    pub fn accept_timeline_for_source(
        &mut self,
        source_generation: u64,
        generation: ReplaySessionGeneration,
        snapshot: ReplayAnalysisSnapshot,
    ) -> Result<bool, ReplayControllerError> {
        if !self.host.replay_session_active
            || self.host.source_generation != Some(source_generation)
            || self.host.replay_analysis_error.is_some()
        {
            return Ok(false);
        }
        self.accept_timeline(generation, snapshot)
    }

    pub fn begin_scrub(&mut self) -> Result<(), ReplayControllerError> {
        self.ensure_action_available()?;
        let cursor_us = self
            .displayed_cursor_us()
            .ok_or(ReplayControllerError::NoTimeline)?;
        let timeline = self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline
            .clone();
        self.scrubbing = Some(ScrubSession {
            initial_us: cursor_us,
            target_us: cursor_us,
            resume_playback: timeline.playing,
            released: false,
            waiting_for_paint: None,
        });
        self.last_scrub_paint_latency = None;
        self.last_message = None;
        self.scrub_paint_wait = None;
        if timeline.playing {
            self.queue(ReplayOperation::SetPlayback { playing: false })?;
        }
        Ok(())
    }

    pub fn update_scrub(&mut self, sensor_time_us: u64) -> Result<(), ReplayControllerError> {
        self.ensure_source_context()?;
        if self.connected.is_none() {
            return Err(ReplayControllerError::TransportUnavailable);
        }
        let range = self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline
            .sensor_time_range;
        if !range.contains(sensor_time_us) {
            return Err(ReplayControllerError::InvalidRange(
                "The scrub cursor must stay inside the actual half-open sensor-time bounds.".into(),
            ));
        }
        if self.scrubbing.is_none() {
            return Err(ReplayControllerError::InvalidParameters(
                "Begin a timeline drag before updating its cursor.".into(),
            ));
        }
        let mut queue_seek = false;
        let mut retarget = None;
        if let Some(scrub) = self.scrubbing.as_mut() {
            if scrub.released {
                return Err(ReplayControllerError::InvalidParameters(
                    "The timeline drag has already been released.".into(),
                ));
            }
            scrub.target_us = sensor_time_us;
            if let Some(pending) = self.pending.as_mut() {
                if pending.dispatch_state == DispatchState::QueuedForAdapter
                    && matches!(pending.request.operation, ReplayOperation::Seek { .. })
                {
                    let request_id = pending.request.request_id;
                    pending.request.operation = ReplayOperation::Seek {
                        sensor_time_us,
                        reset_temporal_state: true,
                    };
                    retarget = Some(request_id);
                }
            } else if scrub
                .waiting_for_paint
                .as_ref()
                .is_none_or(|wait| wait.result_accepted)
            {
                scrub.waiting_for_paint = None;
                queue_seek = true;
            }
        }
        if let Some(request_id) = retarget {
            if let Some(request) = self
                .outbox
                .iter_mut()
                .find(|request| request.request_id == request_id)
            {
                request.operation = ReplayOperation::Seek {
                    sensor_time_us,
                    reset_temporal_state: true,
                };
            }
            if let Some(wait) = self
                .scrubbing
                .as_mut()
                .and_then(|scrub| scrub.waiting_for_paint.as_mut())
            {
                wait.target_us = sensor_time_us;
            }
        }
        if queue_seek {
            self.queue_scrub_seek()?;
        }
        Ok(())
    }

    pub fn scrub_target_us(&self) -> Option<u64> {
        self.scrubbing.as_ref().map(|scrub| scrub.target_us)
    }

    pub fn release_scrub(&mut self) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
        self.ensure_source_context()?;
        if self.connected.is_none() {
            return Err(ReplayControllerError::TransportUnavailable);
        }
        let Some(scrub) = self.scrubbing.as_mut() else {
            return Ok(None);
        };
        scrub.released = true;
        let pending_request_id = self
            .pending
            .as_ref()
            .map(|pending| pending.request.request_id);
        Ok(self.advance_scrub()?.or(pending_request_id))
    }

    pub fn cancel_scrub(&mut self) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
        self.ensure_source_context()?;
        if self.connected.is_none() {
            return Err(ReplayControllerError::TransportUnavailable);
        }
        let Some(scrub) = self.scrubbing.as_mut() else {
            return Ok(None);
        };
        let target_us = scrub.initial_us;
        scrub.target_us = target_us;
        scrub.released = true;
        if let Some(pending) = self.pending.as_mut() {
            if pending.dispatch_state == DispatchState::QueuedForAdapter
                && matches!(pending.request.operation, ReplayOperation::Seek { .. })
            {
                let request_id = pending.request.request_id;
                pending.request.operation = ReplayOperation::Seek {
                    sensor_time_us: target_us,
                    reset_temporal_state: true,
                };
                if let Some(request) = self
                    .outbox
                    .iter_mut()
                    .find(|request| request.request_id == request_id)
                {
                    request.operation = ReplayOperation::Seek {
                        sensor_time_us: target_us,
                        reset_temporal_state: true,
                    };
                }
                if let Some(wait) = self
                    .scrubbing
                    .as_mut()
                    .and_then(|scrub| scrub.waiting_for_paint.as_mut())
                {
                    wait.target_us = target_us;
                }
            }
        }
        self.last_message =
            Some("Timeline drag cancelled; restoring its starting position.".into());
        let pending_request_id = self
            .pending
            .as_ref()
            .map(|pending| pending.request.request_id);
        Ok(self.advance_scrub()?.or(pending_request_id))
    }

    pub fn preview_frame_painted(&mut self, sequence: u64, sensor_time_us: u64) -> bool {
        let Some(snapshot) = self.snapshot() else {
            return false;
        };
        if !snapshot.timeline.sensor_time_range.contains(sensor_time_us) {
            return false;
        }
        let follows_playback = snapshot.timeline.playing && self.scrubbing.is_none();
        if self
            .last_painted_preview_sequence
            .is_some_and(|previous| sequence <= previous)
        {
            return false;
        }
        self.last_painted_preview_sequence = Some(sequence);
        let cursor_changed = follows_playback && self.painted_cursor_us != Some(sensor_time_us);
        if follows_playback {
            self.painted_cursor_us = Some(sensor_time_us);
        }
        if let Some(wait) = self
            .scrubbing
            .as_mut()
            .and_then(|scrub| scrub.waiting_for_paint.as_mut())
        {
            if sequence > wait.painted_after_sequence && sensor_time_us == wait.target_us {
                wait.target_frame_painted = true;
            }
        }
        if let Some(wait) = self.scrub_paint_wait.as_mut() {
            if sequence > wait.painted_after_sequence && sensor_time_us == wait.target_us {
                wait.target_frame_painted = true;
            }
        }
        self.acknowledge_scrub_paint() || cursor_changed
    }

    fn acknowledge_scrub_paint(&mut self) -> bool {
        let observation = self
            .scrubbing
            .as_ref()
            .and_then(|scrub| scrub.waiting_for_paint.as_ref())
            .filter(|wait| wait.result_accepted && wait.target_frame_painted)
            .or_else(|| {
                self.scrub_paint_wait
                    .as_ref()
                    .filter(|wait| wait.result_accepted && wait.target_frame_painted)
            })
            .and_then(|wait| {
                (wait.result_accepted && wait.target_frame_painted)
                    .then(|| (wait.request_id, wait.requested_at.elapsed()))
            });
        let Some((request_id, latency)) = observation else {
            return false;
        };
        self.last_scrub_paint_latency = Some(latency);
        if let Some(scrub) = self.scrubbing.as_mut() {
            if scrub
                .waiting_for_paint
                .as_ref()
                .is_some_and(|wait| wait.request_id == request_id)
            {
                scrub.waiting_for_paint = None;
            }
        }
        if self
            .scrub_paint_wait
            .as_ref()
            .is_some_and(|wait| wait.request_id == request_id)
        {
            self.scrub_paint_wait = None;
        }
        if let Err(error) = self.advance_scrub() {
            self.last_message = Some(error.to_string());
        }
        true
    }

    pub fn last_scrub_paint_latency(&self) -> Option<Duration> {
        self.last_scrub_paint_latency
    }

    fn queue_scrub_seek(&mut self) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
        if self.pending.is_some()
            || self
                .scrubbing
                .as_ref()
                .is_none_or(|scrub| scrub.waiting_for_paint.is_some())
        {
            return Ok(None);
        }
        let target_us = self
            .scrubbing
            .as_ref()
            .ok_or(ReplayControllerError::NoTimeline)?
            .target_us;
        let current = self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline
            .cursor_us;
        if target_us == current {
            return Ok(None);
        }
        let request_id = self.queue(ReplayOperation::Seek {
            sensor_time_us: target_us,
            reset_temporal_state: true,
        })?;
        let painted_after_sequence = self.last_painted_preview_sequence.unwrap_or(0);
        if let Some(scrub) = self.scrubbing.as_mut() {
            scrub.waiting_for_paint = Some(ScrubSeekWait {
                request_id,
                target_us,
                painted_after_sequence,
                result_accepted: false,
                target_frame_painted: false,
                requested_at: Instant::now(),
            });
        }
        Ok(Some(request_id))
    }

    fn advance_scrub(&mut self) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
        if let Some(pending) = self.pending.as_ref() {
            return Ok(Some(pending.request.request_id));
        }
        let Some(scrub) = self.scrubbing.as_ref() else {
            return Ok(None);
        };
        if scrub
            .waiting_for_paint
            .as_ref()
            .is_some_and(|wait| !wait.result_accepted)
        {
            return Ok(None);
        }
        let target_us = scrub.target_us;
        let released = scrub.released;
        let resume_playback = scrub.resume_playback;
        let timeline = self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline
            .clone();
        if target_us != timeline.cursor_us {
            self.scrubbing.as_mut().unwrap().waiting_for_paint = None;
            return self.queue_scrub_seek();
        }
        if !released {
            return Ok(None);
        }
        self.scrubbing.as_mut().unwrap().waiting_for_paint = None;
        if resume_playback && !timeline.playing {
            return self
                .queue(ReplayOperation::SetPlayback { playing: true })
                .map(Some);
        }
        self.scrubbing = None;
        Ok(None)
    }

    fn reconcile_scrub_result(
        &mut self,
        request_id: ReplayRequestId,
        operation: &ReplayOperation,
        _preview_sequence: Option<u64>,
    ) {
        match operation {
            ReplayOperation::SetPlayback { playing: false } => {
                if self
                    .snapshot()
                    .is_some_and(|snapshot| !snapshot.timeline.playing)
                {
                    if let Err(error) = self.advance_scrub() {
                        self.last_message = Some(error.to_string());
                    }
                } else {
                    self.scrubbing = None;
                }
            }
            ReplayOperation::Seek { sensor_time_us, .. } => {
                let accepted = self
                    .snapshot()
                    .is_some_and(|snapshot| snapshot.timeline.cursor_us == *sensor_time_us);
                let Some(wait) = self
                    .scrubbing
                    .as_ref()
                    .and_then(|scrub| scrub.waiting_for_paint.as_ref())
                else {
                    return;
                };
                if wait.request_id != request_id || wait.target_us != *sensor_time_us {
                    return;
                }
                if accepted {
                    if let Some(wait) = self
                        .scrubbing
                        .as_mut()
                        .and_then(|scrub| scrub.waiting_for_paint.as_mut())
                    {
                        wait.result_accepted = true;
                        self.scrub_paint_wait = Some(wait.clone());
                    }
                    if !self.acknowledge_scrub_paint() {
                        if let Err(error) = self.advance_scrub() {
                            self.last_message = Some(error.to_string());
                        }
                    }
                } else {
                    let resume_playback = self
                        .scrubbing
                        .as_ref()
                        .is_some_and(|scrub| scrub.resume_playback);
                    self.scrubbing = None;
                    if resume_playback
                        && self
                            .snapshot()
                            .is_some_and(|snapshot| !snapshot.timeline.playing)
                    {
                        let last_message = self.last_message.clone();
                        let _ = self.queue(ReplayOperation::SetPlayback { playing: true });
                        self.last_message = last_message;
                    }
                }
            }
            ReplayOperation::SetPlayback { playing: true } => {
                self.scrubbing = None;
            }
            _ => {}
        }
    }

    pub fn request_seek(
        &mut self,
        sensor_time_us: u64,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        let timeline = &self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline;
        if !timeline.sensor_time_range.contains(sensor_time_us) {
            return Err(ReplayControllerError::InvalidRange(
                "Seek position must be inside the actual half-open sensor-time bounds.".into(),
            ));
        }
        self.scrubbing = None;
        self.queue(ReplayOperation::Seek {
            sensor_time_us,
            reset_temporal_state: true,
        })
    }

    pub fn request_playback(
        &mut self,
        playing: bool,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        self.queue(ReplayOperation::SetPlayback { playing })
    }

    pub fn request_step_backward(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        self.request_step(false)
    }

    pub fn request_step_forward(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        self.request_step(true)
    }

    fn request_step(&mut self, forward: bool) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        let timeline = &self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline;
        if timeline.playing {
            let request_id = self.queue(ReplayOperation::SetPlayback { playing: false })?;
            self.step_after_pause = Some(if forward {
                StepDirection::Forward
            } else {
                StepDirection::Backward
            });
            return Ok(request_id);
        }
        let target = if forward {
            timeline.next_step_target_us
        } else {
            timeline.previous_step_target_us
        }
        .ok_or_else(|| {
            ReplayControllerError::InvalidRange(if forward {
                "No forward sensor-time step is available.".into()
            } else {
                "No backward sensor-time step is available.".into()
            })
        })?;
        let current = timeline.cursor_us;
        let operation = if forward {
            ReplayOperation::StepForward {
                from_sensor_time_us: current,
                to_sensor_time_us: target,
                reset_temporal_state: true,
            }
        } else {
            ReplayOperation::StepBackward {
                from_sensor_time_us: current,
                to_sensor_time_us: target,
                reset_temporal_state: true,
            }
        };
        self.queue(operation)
    }

    pub fn request_set_in_point(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        let timeline = &self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline;
        if timeline
            .out_point_us_exclusive
            .is_some_and(|end| u128::from(timeline.cursor_us) >= end)
        {
            return Err(ReplayControllerError::InvalidRange(
                "The in point must be earlier than the half-open out point.".into(),
            ));
        }
        self.queue(ReplayOperation::SetInPoint {
            sensor_time_us: timeline.cursor_us,
        })
    }

    pub fn request_set_out_point(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        let timeline = &self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline;
        if timeline
            .in_point_us
            .is_some_and(|start| timeline.cursor_us <= start)
            || timeline.cursor_us == timeline.sensor_time_range.start_us
        {
            return Err(ReplayControllerError::InvalidRange(
                "The exclusive out point must be later than the in point and source start.".into(),
            ));
        }
        self.queue(ReplayOperation::SetOutPoint {
            end_us_exclusive: u128::from(timeline.cursor_us),
        })
    }

    pub fn request_set_range(
        &mut self,
        range: SensorTimeRange,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        let bounds = self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline
            .sensor_time_range;
        SensorTimeRange::new(range.start_us, range.end_us_exclusive)?;
        if !bounds.includes(range) {
            return Err(ReplayControllerError::InvalidRange(
                "The selected half-open range must remain inside the actual replay bounds.".into(),
            ));
        }
        self.queue(ReplayOperation::SetRange { range })
    }

    pub fn replace_draft_filters(
        &mut self,
        filters: ReplayFilterChain,
    ) -> Result<(), ReplayControllerError> {
        self.ensure_editable()?;
        filters.validate_identity()?;
        self.draft_filters = Some(filters.clone());
        self.filters_dirty = self
            .snapshot()
            .is_some_and(|snapshot| snapshot.filters != filters);
        self.last_message = None;
        Ok(())
    }

    pub fn add_filter(&mut self, kind: ReplayFilterKind) -> Result<(), ReplayControllerError> {
        self.ensure_editable()?;
        let snapshot = self.snapshot().ok_or(ReplayControllerError::NoTimeline)?;
        let mut filters = self
            .draft_filters
            .clone()
            .ok_or(ReplayControllerError::NoTimeline)?;
        if filters.filters.iter().any(|filter| filter.kind() == kind) {
            return Err(ReplayControllerError::InvalidParameters(format!(
                "{} is already in the filter chain.",
                kind.label()
            )));
        }
        let time = snapshot.timeline.sensor_time_range;
        let geometry = snapshot.timeline.geometry;
        let filter = match kind {
            ReplayFilterKind::TemporalRange => {
                ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
                    start_us: time.start_us,
                    end_us_exclusive: time.end_us_exclusive(),
                })
            }
            ReplayFilterKind::SpatialRoi => ReplayFilterSpec::SpatialRoi(SpatialROIFilter {
                x_min: 0,
                y_min: 0,
                x_max_exclusive: geometry.width,
                y_max_exclusive: geometry.height,
            }),
            ReplayFilterKind::Polarity => ReplayFilterSpec::Polarity(PolarityFilter {
                include_on: true,
                include_off: true,
            }),
            ReplayFilterKind::PerPixelRefractory => {
                ReplayFilterSpec::PerPixelRefractory(PerPixelRefractoryFilter { refractory_us: 1 })
            }
            ReplayFilterKind::SpatiotemporalNeighbor => {
                ReplayFilterSpec::SpatiotemporalNeighbor(SpatiotemporalNeighborFilter {
                    time_window_us: 1,
                    radius_px: 1,
                    min_neighbors: 1,
                })
            }
        };
        filters.filters.push(filter);
        filters.validate_identity()?;
        filters.validate(time.as_exclusive_range(), geometry)?;
        self.replace_draft_filters(filters)
    }

    pub fn remove_filter(&mut self, index: usize) -> Result<(), ReplayControllerError> {
        self.ensure_editable()?;
        let mut filters = self
            .draft_filters
            .clone()
            .ok_or(ReplayControllerError::NoTimeline)?;
        if index >= filters.filters.len() {
            return Err(ReplayControllerError::InvalidParameters(
                "Filter row no longer exists.".into(),
            ));
        }
        filters.filters.remove(index);
        self.replace_draft_filters(filters)
    }

    pub fn move_filter(&mut self, index: usize, upward: bool) -> Result<(), ReplayControllerError> {
        self.ensure_editable()?;
        let mut filters = self
            .draft_filters
            .clone()
            .ok_or(ReplayControllerError::NoTimeline)?;
        let target = if upward {
            index.checked_sub(1)
        } else if index + 1 < filters.filters.len() {
            Some(index + 1)
        } else {
            None
        }
        .ok_or_else(|| {
            ReplayControllerError::InvalidParameters(
                "The filter is already at that end of the ordered chain.".into(),
            )
        })?;
        if index >= filters.filters.len() {
            return Err(ReplayControllerError::InvalidParameters(
                "Filter row no longer exists.".into(),
            ));
        }
        filters.filters.swap(index, target);
        self.replace_draft_filters(filters)
    }

    pub fn update_filter_parameter(
        &mut self,
        field: ReplayFilterField,
        value: &str,
    ) -> Result<(), ReplayControllerError> {
        self.ensure_editable()?;
        let mut filters = self
            .draft_filters
            .clone()
            .ok_or(ReplayControllerError::NoTimeline)?;
        field.update(&mut filters, value)?;
        filters.validate_identity()?;
        self.replace_draft_filters(filters)
    }

    pub fn toggle_polarity(
        &mut self,
        index: usize,
        include_on: bool,
    ) -> Result<(), ReplayControllerError> {
        self.ensure_editable()?;
        let mut filters = self
            .draft_filters
            .clone()
            .ok_or(ReplayControllerError::NoTimeline)?;
        let Some(ReplayFilterSpec::Polarity(polarity)) = filters.filters.get_mut(index) else {
            return Err(ReplayControllerError::InvalidParameters(
                "The selected filter row is not a polarity filter.".into(),
            ));
        };
        if include_on {
            polarity.include_on = !polarity.include_on;
        } else {
            polarity.include_off = !polarity.include_off;
        }
        self.replace_draft_filters(filters)
    }

    pub fn request_apply_filters(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        let snapshot = self.snapshot().ok_or(ReplayControllerError::NoTimeline)?;
        let filters = self
            .draft_filters
            .clone()
            .ok_or(ReplayControllerError::NoTimeline)?;
        filters.validate(
            snapshot.timeline.sensor_time_range.as_exclusive_range(),
            snapshot.timeline.geometry,
        )?;
        if filters == snapshot.filters {
            return Err(ReplayControllerError::NoChanges);
        }
        self.queue(ReplayOperation::SetFilters {
            filters,
            preserve_original_events: true,
            reset_temporal_state: true,
        })
    }

    pub fn request_reset_filters(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        self.queue(ReplayOperation::ResetFilters {
            preserve_original_events: true,
            reset_temporal_state: true,
        })
    }

    pub fn request_set_bypass(
        &mut self,
        bypassed: bool,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        self.queue(ReplayOperation::SetBypass {
            bypassed,
            preserve_original_events: true,
            reset_temporal_state: true,
        })
    }

    pub fn request_export_clip(
        &mut self,
        mode: ClipExportMode,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        let (generation, snapshot) = self
            .connected
            .as_ref()
            .ok_or(ReplayControllerError::NoTimeline)?;
        let range = snapshot
            .timeline
            .selection()?
            .ok_or(ReplayControllerError::NoSelection)?;
        if self.host.export_directory.as_os_str().is_empty() {
            return Err(ReplayControllerError::InvalidParameters(
                "No clip export destination has been provided by Settings.".into(),
            ));
        }
        if mode == ClipExportMode::FilteredDerived && snapshot.filters.filters.is_empty() {
            return Err(ReplayControllerError::InvalidParameters(
                "Filtered Derived requires at least one applied pcap-n51.17 filter.".into(),
            ));
        }
        if mode == ClipExportMode::FilteredDerived && self.filters_dirty {
            return Err(ReplayControllerError::InvalidParameters(
                "Apply the draft filter chain before exporting a filtered derived clip.".into(),
            ));
        }
        let request_id = ReplayRequestId(
            self.next_request_id
                .checked_add(1)
                .ok_or(ReplayControllerError::RequestSequenceExhausted)?,
        );
        let filter_specs = if mode == ClipExportMode::FilteredDerived {
            snapshot.filters.clone()
        } else {
            ReplayFilterChain::empty()
        };
        let output_path = clip_output_path(
            &snapshot.timeline.source_path,
            &self.host.export_directory,
            range,
            mode,
            *generation,
            request_id,
        );
        self.queue(ReplayOperation::ExportClip {
            range,
            mode,
            filter_specs,
            output_path,
            source_generation: *generation,
        })
    }

    pub fn export_destination(&self, mode: ClipExportMode) -> Option<PathBuf> {
        if let Some(request) = self.pending.as_ref().and_then(|pending| {
            if let ReplayOperation::ExportClip { output_path, .. } = &pending.request.operation {
                Some(output_path)
            } else {
                None
            }
        }) {
            return Some(request.clone());
        }
        if self.host.export_directory.as_os_str().is_empty() {
            return None;
        }
        let (generation, snapshot) = self.connected.as_ref()?;
        let range = snapshot.timeline.selection().ok().flatten()?;
        let request_id = ReplayRequestId(self.next_request_id.checked_add(1)?);
        Some(clip_output_path(
            &snapshot.timeline.source_path,
            &self.host.export_directory,
            range,
            mode,
            *generation,
            request_id,
        ))
    }

    pub fn take_requests(&mut self) -> Vec<ReplayAnalysisRequest> {
        std::mem::take(&mut self.outbox)
    }

    pub fn take_export_cancel_requests(&mut self) -> Vec<ReplayExportCancelRequest> {
        std::mem::take(&mut self.export_cancel_requests)
    }

    pub fn request_cancel_export(&mut self) -> Result<(), ReplayControllerError> {
        self.ensure_source_context()?;
        if !self.can_cancel_export() {
            return Err(
                if self.pending.as_ref().is_some_and(|pending| {
                    matches!(
                        &pending.request.operation,
                        ReplayOperation::ExportClip { .. }
                    )
                }) {
                    ReplayControllerError::RequestPending
                } else {
                    ReplayControllerError::NoExportPending
                },
            );
        }
        let pending = self
            .pending
            .as_ref()
            .ok_or(ReplayControllerError::NoExportPending)?;
        self.export_cancel_requests.push(ReplayExportCancelRequest {
            generation: pending.request.generation,
            export_request_id: pending.request.request_id,
        });
        self.export_cancel_requested = true;
        self.last_message = Some(format!(
            "Cancellation requested for clip export {}; waiting for the worker's cancellation result.",
            pending.request.request_id.0
        ));
        Ok(())
    }

    pub fn mark_dispatched(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
    ) -> bool {
        let Some(pending) = self.pending.as_mut() else {
            return false;
        };
        if pending.request.generation != generation
            || pending.request.request_id != request_id
            || pending.dispatch_state != DispatchState::QueuedForAdapter
        {
            return false;
        }
        pending.dispatch_state = DispatchState::AwaitingResult;
        self.last_message = None;
        true
    }

    pub fn reject_queued_request(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
        message: String,
    ) -> bool {
        let Some(pending) = self.pending.as_ref() else {
            return false;
        };
        if pending.request.generation != generation
            || pending.request.request_id != request_id
            || pending.dispatch_state != DispatchState::QueuedForAdapter
        {
            return false;
        }
        let operation = pending.request.operation.clone();
        self.pending = None;
        self.step_after_pause = None;
        self.export_progress = None;
        self.export_cancel_requested = false;
        self.last_message = Some(format!(
            "Replay request {} was not delivered: {message}",
            request_id.0
        ));
        self.reconcile_scrub_result(request_id, &operation, None);
        true
    }

    pub fn cancel_delivery_failed(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
        message: String,
    ) -> bool {
        if !self.export_cancel_requested
            || !self.pending.as_ref().is_some_and(|pending| {
                pending.request.generation == generation
                    && pending.request.request_id == request_id
                    && matches!(
                        &pending.request.operation,
                        ReplayOperation::ExportClip { .. }
                    )
            })
        {
            return false;
        }
        self.export_cancel_requested = false;
        self.last_message = Some(format!(
            "Clip export cancellation was not delivered: {message}"
        ));
        true
    }

    pub fn receive_progress(&mut self, event: ReplayAnalysisProgressEvent) -> bool {
        let Some((generation, _)) = self.connected.as_ref() else {
            return false;
        };
        let Some(pending) = self.pending.as_ref() else {
            return false;
        };
        if event.generation != *generation
            || pending.request.generation != event.generation
            || pending.request.request_id != event.request_id
            || pending.dispatch_state != DispatchState::AwaitingResult
            || !matches!(
                &pending.request.operation,
                ReplayOperation::ExportClip { .. }
            )
            || !event.progress.is_valid_after(self.export_progress.as_ref())
        {
            return false;
        }
        self.export_progress = Some(event.progress);
        let progress = self.export_progress.as_ref().unwrap();
        self.last_message = Some(format!(
            "Clip export progress · input {} events, {} triggers · selected {} events, {} triggers · {} decoded sensor bytes, {} output payload bytes.",
            progress.input_events,
            progress.input_triggers,
            progress.selected_events,
            progress.selected_triggers,
            progress.decoded_sensor_bytes,
            progress.output_payload_bytes
        ));
        true
    }

    #[cfg(test)]
    pub fn receive_result(&mut self, result: ReplayAnalysisResult) -> bool {
        self.receive_result_with_preview(result, None)
    }

    pub fn receive_result_with_preview(
        &mut self,
        result: ReplayAnalysisResult,
        preview_sequence: Option<u64>,
    ) -> bool {
        let Some((generation, _)) = self.connected.as_ref() else {
            return false;
        };
        let Some(pending) = self.pending.as_ref() else {
            return false;
        };
        if result.generation != *generation
            || pending.request.generation != result.generation
            || pending.request.request_id != result.request_id
            || pending.dispatch_state != DispatchState::AwaitingResult
        {
            return false;
        }
        let request_id = pending.request.request_id;
        let operation = pending.request.operation.clone();
        let pending = self.pending.take().unwrap();
        let step_after_pause = self.step_after_pause.take();
        self.export_cancel_requests.clear();
        self.export_cancel_requested = false;
        let mut snapshot_applied = false;
        match result.outcome {
            ReplayAnalysisOutcome::Rejected(message) => {
                self.last_message = Some(format!(
                    "Replay request {} was rejected; the last acknowledged state remains active: {message}",
                    result.request_id.0
                ));
            }
            ReplayAnalysisOutcome::ExportFailed(message) => {
                if let ReplayOperation::ExportClip { mode, .. } = pending.request.operation {
                    self.last_message =
                        Some(format!("{} clip export failed: {message}", mode.label()));
                } else {
                    self.last_message = Some(
                        "The replay adapter returned an export failure for a non-export request."
                            .into(),
                    );
                }
            }
            ReplayAnalysisOutcome::ExportCancelled(message) => {
                if let ReplayOperation::ExportClip { mode, .. } = pending.request.operation {
                    self.last_message = Some(format!(
                        "{} clip export cancelled by the worker: {message}",
                        mode.label()
                    ));
                } else {
                    self.last_message = Some(
                        "The replay adapter returned an export cancellation for a non-export request.".into(),
                    );
                }
                self.export_cancel_requested = false;
            }
            ReplayAnalysisOutcome::Exported(receipt) => {
                self.reconcile_export(&pending.request, receipt);
            }
            ReplayAnalysisOutcome::Applied {
                snapshot,
                temporal_state_reset,
            } => {
                snapshot_applied = self.reconcile_applied(
                    &pending.request.operation,
                    snapshot,
                    temporal_state_reset,
                );
            }
        }
        self.reconcile_scrub_result(request_id, &operation, preview_sequence);
        if let Some(direction) = step_after_pause {
            if snapshot_applied
                && matches!(operation, ReplayOperation::SetPlayback { playing: false })
                && self
                    .snapshot()
                    .is_some_and(|snapshot| !snapshot.timeline.playing)
            {
                if let Err(error) = self.request_step(direction == StepDirection::Forward) {
                    self.last_message = Some(error.to_string());
                }
            }
        }
        true
    }

    fn reconcile_export(&mut self, request: &ReplayAnalysisRequest, receipt: ClipExportReceipt) {
        let (range, mode, filter_specs, output_path) = match &request.operation {
            ReplayOperation::ExportClip {
                range,
                mode,
                filter_specs,
                output_path,
                ..
            } => (*range, *mode, filter_specs, output_path),
            _ => {
                self.last_message = Some(
                    "The replay adapter returned a clip receipt for a non-export request.".into(),
                );
                return;
            }
        };
        if receipt.clip_type != mode
            || receipt.start_sensor_time_us != range.start_us
            || receipt.end_sensor_time_us_exclusive != range.end_us_exclusive
            || receipt.input_identity.path != request.input_path
            || receipt.output_path != *output_path
            || receipt.output_path == receipt.input_identity.path
            || receipt.output_path.parent() != Some(self.host.export_directory.as_path())
            || (mode == ClipExportMode::OriginalEvents
                && receipt.applied_filters_json.trim() != "[]")
            || (mode == ClipExportMode::FilteredDerived
                && (filter_specs.filters.is_empty()
                    || receipt.applied_filters_json.trim().is_empty()
                    || receipt.applied_filters_json.trim() == "[]"))
        {
            self.last_message = Some(
                "The replay adapter returned a clip receipt that does not match the tested MCAP clip API request; no export is marked successful.".into(),
            );
            return;
        }
        self.export_cancel_requested = false;
        self.last_message = Some(format!(
            "Exported {} [{}, {}) µs · {} events · {} triggers · {} bytes · {}.",
            mode.label(),
            range.start_us,
            range.end_us_exclusive,
            receipt.events_written,
            receipt.triggers_written,
            receipt.output_file_bytes,
            receipt.output_path.display()
        ));
    }

    fn reconcile_applied(
        &mut self,
        operation: &ReplayOperation,
        snapshot: ReplayAnalysisSnapshot,
        temporal_state_reset: bool,
    ) -> bool {
        if let Err(error) = snapshot.validate() {
            self.last_message = Some(format!(
                "Replay adapter returned an invalid snapshot; prior acknowledged state remains active: {error}"
            ));
            return false;
        }
        let Some((generation, previous)) = self.connected.as_ref() else {
            return false;
        };
        if snapshot.timeline.source_path != previous.timeline.source_path
            || !operation.matches(&snapshot)
        {
            self.last_message = Some(
                "Replay adapter result did not match its request; prior acknowledged state remains active.".into(),
            );
            return false;
        }
        if operation.requires_temporal_reset() && !temporal_state_reset {
            self.last_message = Some(
                "Replay adapter did not acknowledge the required temporal-state reset; prior acknowledged state remains active.".into(),
            );
            return false;
        }
        let filters = snapshot.filters.clone();
        self.connected = Some((*generation, snapshot));
        self.painted_cursor_us = None;
        if matches!(
            operation,
            ReplayOperation::SetFilters { .. } | ReplayOperation::ResetFilters { .. }
        ) || !self.filters_dirty
        {
            self.draft_filters = Some(filters);
            self.filters_dirty = false;
        }
        self.last_message = Some("Replay analysis state acknowledged by the adapter.".into());
        true
    }

    fn queue(
        &mut self,
        operation: ReplayOperation,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        if self.pending.is_some() || self.outbox.len() >= MAX_OUTSTANDING_REQUESTS {
            return Err(ReplayControllerError::RequestPending);
        }
        let (generation, snapshot) = self
            .connected
            .as_ref()
            .ok_or(ReplayControllerError::NoTimeline)?;
        let request_id = ReplayRequestId(
            self.next_request_id
                .checked_add(1)
                .ok_or(ReplayControllerError::RequestSequenceExhausted)?,
        );
        self.next_request_id = request_id.0;
        let input_path = snapshot.timeline.source_path.clone();
        let is_export = matches!(&operation, ReplayOperation::ExportClip { .. });
        let request = ReplayAnalysisRequest {
            generation: *generation,
            request_id,
            input_path,
            operation,
        };
        self.pending = Some(PendingRequest {
            request: request.clone(),
            dispatch_state: DispatchState::QueuedForAdapter,
        });
        self.outbox.push(request);
        self.export_cancel_requested = false;
        if is_export {
            self.export_progress = Some(ClipExportProgress::default());
        }
        self.last_message = Some(format!(
            "Replay request {} queued for the adapter; applied state is unchanged until acknowledgement.",
            request_id.0
        ));
        Ok(request_id)
    }

    fn ensure_source_context(&self) -> Result<(), ReplayControllerError> {
        if self.host.source != Source::Replay {
            return Err(ReplayControllerError::ReplayOnly);
        }
        if self.host.live_session_active {
            return Err(ReplayControllerError::LiveSessionLocked);
        }
        if self.host.live_recording_active {
            return Err(ReplayControllerError::LiveRecordingLocked);
        }
        if !self.host.replay_session_active
            || self.host.source_generation.is_none()
            || self.host.replay_analysis_error.is_some()
        {
            return Err(ReplayControllerError::TransportUnavailable);
        }
        Ok(())
    }

    fn ensure_action_available(&self) -> Result<(), ReplayControllerError> {
        self.ensure_source_context()?;
        if self.connected.is_none() {
            return Err(ReplayControllerError::TransportUnavailable);
        }
        if self.pending.is_some() {
            return Err(ReplayControllerError::RequestPending);
        }
        Ok(())
    }

    fn ensure_editable(&self) -> Result<(), ReplayControllerError> {
        self.ensure_action_available()?;
        Ok(())
    }
}

impl ReplayOperation {
    fn matches(&self, snapshot: &ReplayAnalysisSnapshot) -> bool {
        match self {
            Self::SetPlayback { playing } => snapshot.timeline.playing == *playing,
            Self::Seek { sensor_time_us, .. }
            | Self::StepBackward {
                to_sensor_time_us: sensor_time_us,
                ..
            }
            | Self::StepForward {
                to_sensor_time_us: sensor_time_us,
                ..
            } => snapshot.timeline.cursor_us == *sensor_time_us,
            Self::SetInPoint { sensor_time_us } => {
                snapshot.timeline.in_point_us == Some(*sensor_time_us)
            }
            Self::SetOutPoint { end_us_exclusive } => {
                snapshot.timeline.out_point_us_exclusive == Some(*end_us_exclusive)
            }
            Self::SetRange { range } => {
                snapshot.timeline.in_point_us == Some(range.start_us)
                    && snapshot.timeline.out_point_us_exclusive == Some(range.end_us_exclusive)
            }
            Self::SetFilters { filters, .. } => snapshot.filters == *filters,
            Self::SetBypass { bypassed, .. } => snapshot.filters_bypassed == *bypassed,
            Self::ResetFilters { .. } => snapshot.filters == ReplayFilterChain::empty(),
            Self::ExportClip { .. } => false,
        }
    }

    fn requires_temporal_reset(&self) -> bool {
        match self {
            Self::Seek {
                reset_temporal_state,
                ..
            }
            | Self::StepBackward {
                reset_temporal_state,
                ..
            }
            | Self::StepForward {
                reset_temporal_state,
                ..
            }
            | Self::SetFilters {
                reset_temporal_state,
                ..
            }
            | Self::SetBypass {
                reset_temporal_state,
                ..
            }
            | Self::ResetFilters {
                reset_temporal_state,
                ..
            } => *reset_temporal_state,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterParameter {
    TemporalStart,
    TemporalEnd,
    RoiXMin,
    RoiYMin,
    RoiXMaxExclusive,
    RoiYMaxExclusive,
    RefractoryUs,
    NeighborWindowUs,
    NeighborRadiusPx,
    NeighborMinimum,
}

impl FilterParameter {
    fn key(self) -> &'static str {
        match self {
            Self::TemporalStart => "start-us",
            Self::TemporalEnd => "end-us-exclusive",
            Self::RoiXMin => "x-min",
            Self::RoiYMin => "y-min",
            Self::RoiXMaxExclusive => "x-max-exclusive",
            Self::RoiYMaxExclusive => "y-max-exclusive",
            Self::RefractoryUs => "refractory-us",
            Self::NeighborWindowUs => "time-window-us",
            Self::NeighborRadiusPx => "radius-px",
            Self::NeighborMinimum => "min-neighbors",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::TemporalStart => "Start · sensor µs",
            Self::TemporalEnd => "End exclusive · sensor µs",
            Self::RoiXMin => "X minimum · px",
            Self::RoiYMin => "Y minimum · px",
            Self::RoiXMaxExclusive => "X maximum exclusive · px",
            Self::RoiYMaxExclusive => "Y maximum exclusive · px",
            Self::RefractoryUs => "Per-pixel refractory · µs",
            Self::NeighborWindowUs => "Neighbor time window · µs",
            Self::NeighborRadiusPx => "Neighbor radius · px (1–4)",
            Self::NeighborMinimum => "Minimum neighbors · count",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayFilterField {
    pub index: usize,
    pub parameter: FilterParameter,
}

impl ReplayFilterField {
    fn value(self, chain: &ReplayFilterChain) -> Option<String> {
        let filter = chain.filters.get(self.index)?;
        Some(match (filter, self.parameter) {
            (ReplayFilterSpec::TemporalRange(filter), FilterParameter::TemporalStart) => {
                filter.start_us.to_string()
            }
            (ReplayFilterSpec::TemporalRange(filter), FilterParameter::TemporalEnd) => {
                filter.end_us_exclusive.to_string()
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiXMin) => {
                filter.x_min.to_string()
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiYMin) => {
                filter.y_min.to_string()
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiXMaxExclusive) => {
                filter.x_max_exclusive.to_string()
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiYMaxExclusive) => {
                filter.y_max_exclusive.to_string()
            }
            (ReplayFilterSpec::PerPixelRefractory(filter), FilterParameter::RefractoryUs) => {
                filter.refractory_us.to_string()
            }
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborWindowUs,
            ) => filter.time_window_us.to_string(),
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborRadiusPx,
            ) => filter.radius_px.to_string(),
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborMinimum,
            ) => filter.min_neighbors.to_string(),
            _ => return None,
        })
    }

    fn update(
        self,
        chain: &mut ReplayFilterChain,
        value: &str,
    ) -> Result<(), ReplayControllerError> {
        let filter = chain.filters.get_mut(self.index).ok_or_else(|| {
            ReplayControllerError::InvalidParameters("Filter row no longer exists.".into())
        })?;
        let invalid = |expected: &str| {
            ReplayControllerError::InvalidParameters(format!(
                "{} must be {expected}.",
                self.parameter.label()
            ))
        };
        match (filter, self.parameter) {
            (ReplayFilterSpec::TemporalRange(filter), FilterParameter::TemporalStart) => {
                filter.start_us = value
                    .parse()
                    .map_err(|_| invalid("an unsigned 64-bit integer"))?;
            }
            (ReplayFilterSpec::TemporalRange(filter), FilterParameter::TemporalEnd) => {
                filter.end_us_exclusive = value
                    .parse()
                    .map_err(|_| invalid("an integer from 1 through 2^64"))?;
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiXMin) => {
                filter.x_min = value
                    .parse()
                    .map_err(|_| invalid("an integer from 0 through 65536"))?;
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiYMin) => {
                filter.y_min = value
                    .parse()
                    .map_err(|_| invalid("an integer from 0 through 65536"))?;
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiXMaxExclusive) => {
                filter.x_max_exclusive = value
                    .parse()
                    .map_err(|_| invalid("an integer from 0 through 65536"))?;
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiYMaxExclusive) => {
                filter.y_max_exclusive = value
                    .parse()
                    .map_err(|_| invalid("an integer from 0 through 65536"))?;
            }
            (ReplayFilterSpec::PerPixelRefractory(filter), FilterParameter::RefractoryUs) => {
                filter.refractory_us = value
                    .parse()
                    .map_err(|_| invalid("an unsigned 64-bit integer"))?;
            }
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborWindowUs,
            ) => {
                filter.time_window_us = value
                    .parse()
                    .map_err(|_| invalid("an unsigned 64-bit integer"))?;
            }
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborRadiusPx,
            ) => {
                filter.radius_px = value
                    .parse()
                    .map_err(|_| invalid("an integer from 1 through 4"))?;
            }
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborMinimum,
            ) => {
                filter.min_neighbors = value
                    .parse()
                    .map_err(|_| invalid("an unsigned 16-bit integer"))?;
            }
            _ => {
                return Err(ReplayControllerError::InvalidParameters(
                    "The field does not belong to the selected filter.".into(),
                ));
            }
        }
        Ok(())
    }
}

impl ReplayFilterChain {
    fn validate_identity(&self) -> Result<(), ReplayControllerError> {
        if self.filters.len() > MAX_FILTER_COUNT {
            return Err(ReplayControllerError::InvalidParameters(format!(
                "At most {MAX_FILTER_COUNT} distinct filters are supported."
            )));
        }
        let mut seen = [false; MAX_FILTER_COUNT];
        for filter in &self.filters {
            let kind = filter.kind();
            let index = kind.index();
            if seen[index] {
                return Err(ReplayControllerError::InvalidParameters(format!(
                    "{} may appear only once in the ordered filter chain.",
                    kind.label()
                )));
            }
            seen[index] = true;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ReplayTimeUnit {
    #[default]
    Clock,
    Seconds,
    Milliseconds,
    Microseconds,
}

impl ReplayTimeUnit {
    const ALL: [Self; 4] = [
        Self::Clock,
        Self::Seconds,
        Self::Milliseconds,
        Self::Microseconds,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Clock => "Clock",
            Self::Seconds => "s",
            Self::Milliseconds => "ms",
            Self::Microseconds => "µs",
        }
    }

    fn element_id(self) -> &'static str {
        match self {
            Self::Clock => "replay-time-unit-clock",
            Self::Seconds => "replay-time-unit-seconds",
            Self::Milliseconds => "replay-time-unit-milliseconds",
            Self::Microseconds => "replay-time-unit-microseconds",
        }
    }

    fn accessible_label(self) -> &'static str {
        match self {
            Self::Clock => "Clock: display time as a clock",
            Self::Seconds => "s: display time in seconds",
            Self::Milliseconds => "ms: display time in milliseconds",
            Self::Microseconds => "µs: display time in microseconds",
        }
    }

    fn format(self, elapsed_us: u128) -> String {
        match self {
            Self::Clock => format_relative_time(elapsed_us),
            Self::Seconds => format!("{}.{:06} s", elapsed_us / 1_000_000, elapsed_us % 1_000_000),
            Self::Milliseconds => format!("{}.{:03} ms", elapsed_us / 1_000, elapsed_us % 1_000),
            Self::Microseconds => format!("{elapsed_us} µs"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelAction {
    SelectTimeUnit(ReplayTimeUnit),
    TogglePlayback,
    StepBackward,
    StepForward,
    SetInPoint,
    SetOutPoint,
    ClearRange,
    AddFilter(ReplayFilterKind),
    RemoveFilter(usize),
    MoveFilterUp(usize),
    MoveFilterDown(usize),
    TogglePolarityOn(usize),
    TogglePolarityOff(usize),
    ApplyFilters,

    ResetFilters,
    ToggleBypass,
    ToggleAdvancedInspector,
    ToggleFilterChoices,
    SelectExportMode(ClipExportMode),
    ExportClip,
    CancelExport,
    AnalyzeNativeReplay,
    InspectSelectedReplay,
    ToggleRerunLink,
    ToggleRerunDetails,
    ExportNativeReplay,
    CancelNativeJob,
}

enum PanelActivation {
    Request(Result<ReplayRequestId, ReplayControllerError>),
    Draft(Result<(), ReplayControllerError>),
    Cancel(Result<(), ReplayControllerError>),
}

pub struct ReplayAnalysisPanel {
    controller: ReplayAnalysisController,
    supervisor: Option<crate::process_supervisor::Supervisor>,
    track_geometry: Rc<Cell<TimelineTrackGeometry>>,
    track_bounds: Rc<Cell<Option<[f32; 4]>>>,
    focus_handle: FocusHandle,
    export_mode: ClipExportMode,
    time_unit: ReplayTimeUnit,
    time_unit_focus: [FocusHandle; 4],
    native_source_path: Option<PathBuf>,
    native_event_job: native_event_job::NativeEventJobManager,
    native_event_job_snapshot: native_event_job::NativeEventJobSnapshot,
    native_event_job_task: Option<gpui::Task<()>>,
    rerun_link: crate::rerun_link::PlaybackLink,
    _rerun_link_task: gpui::Task<()>,
    editing_filter: Option<ReplayFilterField>,
    edit_buffer: String,
    edit_pristine: bool,
    skip_next_keyboard_event: bool,
    advanced_inspector_open: bool,
    filter_choices_open: bool,
    rerun_details_open: bool,
    message: Option<String>,
}

impl ReplayAnalysisPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let rerun_link = crate::rerun_link::PlaybackLink::new();
        let subscription = rerun_link.subscribe();
        let rerun_link_task = cx.spawn(async move |this, cx| {
            while subscription.changed().await {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        });
        Self {
            controller: ReplayAnalysisController::default(),
            supervisor: None,
            track_geometry: Rc::new(Cell::new(TimelineTrackGeometry::default())),
            track_bounds: Rc::new(Cell::new(None)),
            focus_handle: cx.focus_handle(),
            export_mode: ClipExportMode::OriginalEvents,
            time_unit: ReplayTimeUnit::default(),
            time_unit_focus: std::array::from_fn(|_| cx.focus_handle()),
            native_source_path: None,
            native_event_job: native_event_job::NativeEventJobManager::with_rerun_viewer(
                backend_paths::rerun_app(),
            ),
            native_event_job_snapshot: native_event_job::NativeEventJobSnapshot::default(),
            native_event_job_task: None,
            rerun_link,
            _rerun_link_task: rerun_link_task,
            editing_filter: None,
            edit_buffer: String::new(),
            edit_pristine: false,
            skip_next_keyboard_event: false,
            advanced_inspector_open: false,
            filter_choices_open: false,
            rerun_details_open: false,
            message: None,
        }
    }

    pub fn controller(&self) -> &ReplayAnalysisController {
        &self.controller
    }

    pub fn observed_track_bounds(&self) -> Option<[f32; 4]> {
        self.track_bounds.get()
    }

    pub fn set_supervisor(&mut self, supervisor: crate::process_supervisor::Supervisor) {
        self.supervisor = Some(supervisor);
    }

    pub fn native_jobs(&self) -> native_event_job::NativeEventJobManager {
        self.native_event_job.clone()
    }

    pub fn set_native_source_path(&mut self, source_path: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.native_source_path != source_path {
            self.rerun_link.configure(None);
            if self.native_event_job.snapshot().status.is_active() {
                let _ = self.native_event_job.cancel();
            }
            self.native_source_path = source_path;
            cx.notify();
        }
    }

    pub fn connected_generation(&self) -> Option<ReplaySessionGeneration> {
        self.controller
            .connected
            .as_ref()
            .map(|(generation, _)| *generation)
    }

    pub fn dispatch_requests(
        &mut self,
        supervisor: &crate::process_supervisor::Supervisor,
        cx: &mut Context<Self>,
    ) {
        let requests = self.controller.take_requests();
        let cancellations = self.controller.take_export_cancel_requests();
        let changed = !requests.is_empty() || !cancellations.is_empty();
        for request in requests {
            let generation = request.generation;
            let request_id = request.request_id;
            match supervisor.submit_replay_analysis_request(request) {
                Ok(()) => {
                    self.controller.mark_dispatched(generation, request_id);
                }
                Err(message) => {
                    self.controller
                        .reject_queued_request(generation, request_id, message);
                }
            }
        }
        for request in cancellations {
            let generation = request.generation;
            let request_id = request.export_request_id;
            if let Err(message) = supervisor.cancel_replay_export(request) {
                self.controller
                    .cancel_delivery_failed(generation, request_id, message);
            }
        }
        if changed {
            self.message = self.controller.last_message().map(str::to_owned);
            cx.notify();
        }
    }

    fn dispatch_with_supervisor(&mut self, cx: &mut Context<Self>) {
        if let Some(supervisor) = self.supervisor.clone() {
            self.dispatch_requests(&supervisor, cx);
        }
    }

    pub fn set_host_context(&mut self, host: ReplayHostContext, cx: &mut Context<Self>) {
        if self.controller.host_context() != host {
            if host.source != Source::Replay || !host.replay_session_active {
                self.rerun_link.configure(None);
            }
            if (host.source != Source::Replay || !host.replay_session_active)
                && self.native_event_job.snapshot().status.is_active()
            {
                let _ = self.native_event_job.cancel();
            }
            self.controller.set_host_context(host);
            self.editing_filter = None;
            self.edit_buffer.clear();
            self.edit_pristine = false;
            self.skip_next_keyboard_event = false;
            cx.notify();
        }
    }

    fn native_job_enabled(&self) -> bool {
        self.controller.host.source == Source::Replay
            && self
                .native_source_path
                .as_ref()
                .is_some_and(|source| !source.as_os_str().is_empty())
            && !self.controller.host.recording_active
            && !self.native_event_job_snapshot.status.is_active()
    }

    fn native_export_enabled(&self) -> bool {
        self.native_job_enabled() && !self.controller.host.export_directory.as_os_str().is_empty()
    }

    fn rerun_status_label(&self) -> &'static str {
        use crate::rerun_link::LinkStatus;
        use native_event_job::{NativeEventJobKind, NativeEventJobStatus};

        match self.rerun_link.status() {
            LinkStatus::Connecting => return "Linking…",
            LinkStatus::Following { .. } => return "Linked to Capture",
            LinkStatus::Waiting(_) => return "Link waiting",
            LinkStatus::Independent => {}
        }
        if self.native_event_job_snapshot.kind == Some(NativeEventJobKind::ExportArrays) {
            return "Independent";
        }
        match self.native_event_job_snapshot.status {
            NativeEventJobStatus::Idle => "Not opened",
            NativeEventJobStatus::Starting | NativeEventJobStatus::Running { .. } => "Opening…",
            NativeEventJobStatus::CancelRequested => "Cancelling…",
            NativeEventJobStatus::Completed { .. } => "Opened · Independent",
            NativeEventJobStatus::Cancelled { .. } => "Cancelled",
            NativeEventJobStatus::Failed { .. } => "Could not open",
        }
    }

    fn start_native_job(
        &mut self,
        kind: native_event_job::NativeEventJobKind,
        cx: &mut Context<Self>,
    ) {
        let host = self.controller.host_context();
        if host.source != Source::Replay {
            self.message = Some(
                "Select a recorded MCAP source first. Capture playback need not be running.".into(),
            );
            cx.notify();
            return;
        }
        if host.recording_active {
            self.message =
                Some("Stop recording before opening Rerun or exporting event arrays.".into());
            cx.notify();
            return;
        }
        let Some(source) = self.native_source_path.clone() else {
            self.message =
                Some("No validated replay MCAP is selected for native processing.".into());
            cx.notify();
            return;
        };
        if source.as_os_str().is_empty() {
            self.message =
                Some("No validated replay MCAP is selected for native processing.".into());
            cx.notify();
            return;
        }
        if kind == native_event_job::NativeEventJobKind::ExportArrays
            && host.export_directory.as_os_str().is_empty()
        {
            self.message = Some(
                "Choose an export destination in Settings before exporting event arrays.".into(),
            );
            cx.notify();
            return;
        }
        let destination = match kind {
            native_event_job::NativeEventJobKind::AnalyzeRerun
            | native_event_job::NativeEventJobKind::InspectInterval { .. } => None,
            native_event_job::NativeEventJobKind::ExportArrays => {
                match native_event_job::export_output_path(&source, &host.export_directory) {
                    Ok(destination) => Some(destination),
                    Err(error) => {
                        self.message = Some(error);
                        cx.notify();
                        return;
                    }
                }
            }
        };
        let manager = self.native_event_job.clone();
        let mut subscription = manager.subscribe();
        match manager.start(
            backend_paths::native_events_cli(),
            kind,
            source,
            destination,
        ) {
            Ok(_) => {
                self.rerun_link.configure(None);
                self.native_event_job_snapshot = self.native_event_job.snapshot();
                self.message = None;
                let manager = manager.clone();
                self.native_event_job_task = Some(cx.spawn(async move |this, cx| {
                    while subscription.changed().await {
                        let snapshot = manager.snapshot();
                        let terminal = !snapshot.status.is_active();
                        if this
                            .update(cx, |panel, cx| {
                                panel.native_event_job_snapshot = snapshot;
                                cx.notify();
                            })
                            .is_err()
                        {
                            let _ = manager.cancel();
                            break;
                        }
                        if terminal {
                            break;
                        }
                    }
                }));
            }
            Err(error) => self.message = Some(error),
        }
        cx.notify();
    }

    fn cancel_native_job(&mut self, cx: &mut Context<Self>) {
        match self.native_event_job.cancel() {
            Ok(true) => {
                self.native_event_job_snapshot = self.native_event_job.snapshot();
                self.message =
                    Some("Cancellation requested; waiting for the Rust job to clean up.".into());
            }
            Ok(false) => self.message = Some("No native event job is running.".into()),
            Err(error) => self.message = Some(error),
        }
        cx.notify();
    }

    #[cfg(test)]
    pub fn accept_timeline(
        &mut self,
        generation: ReplaySessionGeneration,
        snapshot: ReplayAnalysisSnapshot,
        cx: &mut Context<Self>,
    ) -> Result<bool, ReplayControllerError> {
        let result = self.controller.accept_timeline(generation, snapshot);
        if result.is_ok() {
            self.sync_rerun_clock();
            self.message = None;
            cx.notify();
        }
        result
    }

    pub fn accept_timeline_for_source(
        &mut self,
        source_generation: u64,
        generation: ReplaySessionGeneration,
        snapshot: ReplayAnalysisSnapshot,
        cx: &mut Context<Self>,
    ) -> Result<bool, ReplayControllerError> {
        let result =
            self.controller
                .accept_timeline_for_source(source_generation, generation, snapshot);
        if result.as_ref().is_ok_and(|accepted| *accepted) {
            self.sync_rerun_clock();
            self.message = None;
            cx.notify();
        }
        result
    }

    #[cfg(test)]
    pub fn take_requests(&mut self) -> Vec<ReplayAnalysisRequest> {
        self.controller.take_requests()
    }

    pub fn receive_progress(
        &mut self,
        event: ReplayAnalysisProgressEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let received = self.controller.receive_progress(event);
        if received {
            self.message = self.controller.last_message().map(str::to_owned);
            cx.notify();
        }
        received
    }

    #[cfg(test)]
    pub fn receive_result(&mut self, result: ReplayAnalysisResult, cx: &mut Context<Self>) -> bool {
        self.receive_result_with_preview(result, None, cx)
    }

    pub fn receive_result_with_preview(
        &mut self,
        result: ReplayAnalysisResult,
        preview_sequence: Option<u64>,
        cx: &mut Context<Self>,
    ) -> bool {
        let accepted = self
            .controller
            .receive_result_with_preview(result, preview_sequence);
        if accepted {
            self.message = self.controller.last_message().map(str::to_owned);
            self.dispatch_with_supervisor(cx);
            self.sync_rerun_clock();
            cx.notify();
        }
        accepted
    }

    pub fn preview_frame_painted(
        &mut self,
        sequence: u64,
        sensor_time_us: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        let playing = self
            .controller
            .snapshot()
            .is_some_and(|snapshot| snapshot.timeline.playing);
        self.rerun_link.submit(sensor_time_us, playing);
        let acknowledged = self
            .controller
            .preview_frame_painted(sequence, sensor_time_us);
        if acknowledged {
            self.message = self.controller.last_message().map(str::to_owned);
            self.dispatch_with_supervisor(cx);
            cx.notify();
        }
        acknowledged
    }

    fn sync_rerun_clock(&self) {
        if let Some(snapshot) = self.controller.snapshot() {
            self.rerun_link
                .submit(snapshot.timeline.cursor_us, snapshot.timeline.playing);
        }
    }

    fn activate(&mut self, action: PanelAction, cx: &mut Context<Self>) {
        match action {
            PanelAction::AnalyzeNativeReplay => {
                self.start_native_job(native_event_job::NativeEventJobKind::AnalyzeRerun, cx);
                return;
            }
            PanelAction::InspectSelectedReplay => {
                if let Some(range) = self
                    .controller
                    .snapshot()
                    .and_then(|snapshot| snapshot.timeline.selection().ok().flatten())
                {
                    self.start_native_job(
                        native_event_job::NativeEventJobKind::InspectInterval {
                            start_us: range.start_us,
                            end_us_exclusive: range.end_us_exclusive,
                        },
                        cx,
                    );
                } else {
                    self.message = Some("Select a nonempty sensor-time interval first.".into());
                    cx.notify();
                }
                return;
            }
            PanelAction::ToggleRerunLink => {
                if self.rerun_link.enabled() {
                    self.rerun_link.configure(None);
                } else if let (Some(source), Some(endpoint)) = (
                    self.native_source_path.clone(),
                    self.native_event_job_snapshot.viewer_endpoint.clone(),
                ) {
                    self.rerun_link.configure(Some((source, endpoint)));
                    self.sync_rerun_clock();
                }
                cx.notify();
                return;
            }
            PanelAction::ToggleRerunDetails => {
                self.rerun_details_open = !self.rerun_details_open;
                cx.notify();
                return;
            }
            PanelAction::ExportNativeReplay => {
                self.start_native_job(native_event_job::NativeEventJobKind::ExportArrays, cx);
                return;
            }
            PanelAction::CancelNativeJob => {
                self.cancel_native_job(cx);
                return;
            }
            _ => {}
        }
        let activation = match action {
            PanelAction::TogglePlayback => {
                let playing = self
                    .controller
                    .snapshot()
                    .map(|snapshot| snapshot.timeline.playing);
                PanelActivation::Request(
                    playing.map_or(Err(ReplayControllerError::NoTimeline), |playing| {
                        self.controller.request_playback(!playing)
                    }),
                )
            }
            PanelAction::StepBackward => {
                PanelActivation::Request(self.controller.request_step_backward())
            }
            PanelAction::StepForward => {
                PanelActivation::Request(self.controller.request_step_forward())
            }
            PanelAction::SetInPoint => {
                PanelActivation::Request(self.controller.request_set_in_point())
            }
            PanelAction::SetOutPoint => {
                PanelActivation::Request(self.controller.request_set_out_point())
            }
            PanelAction::ClearRange => {
                let range = self
                    .controller
                    .snapshot()
                    .map(|snapshot| snapshot.timeline.sensor_time_range.as_exclusive_range());
                PanelActivation::Request(
                    range.map_or(Err(ReplayControllerError::NoTimeline), |range| {
                        self.controller.request_set_range(range)
                    }),
                )
            }
            PanelAction::AddFilter(kind) => {
                PanelActivation::Draft(self.controller.add_filter(kind))
            }
            PanelAction::RemoveFilter(index) => {
                PanelActivation::Draft(self.controller.remove_filter(index))
            }
            PanelAction::MoveFilterUp(index) => {
                PanelActivation::Draft(self.controller.move_filter(index, true))
            }
            PanelAction::MoveFilterDown(index) => {
                PanelActivation::Draft(self.controller.move_filter(index, false))
            }
            PanelAction::TogglePolarityOn(index) => {
                PanelActivation::Draft(self.controller.toggle_polarity(index, true))
            }
            PanelAction::TogglePolarityOff(index) => {
                PanelActivation::Draft(self.controller.toggle_polarity(index, false))
            }
            PanelAction::ApplyFilters => {
                PanelActivation::Request(self.controller.request_apply_filters())
            }

            PanelAction::ResetFilters => {
                PanelActivation::Request(self.controller.request_reset_filters())
            }
            PanelAction::ToggleBypass => {
                let bypassed = self
                    .controller
                    .snapshot()
                    .map(|snapshot| snapshot.filters_bypassed);
                PanelActivation::Request(
                    bypassed.map_or(Err(ReplayControllerError::NoTimeline), |bypassed| {
                        self.controller.request_set_bypass(!bypassed)
                    }),
                )
            }
            PanelAction::ToggleAdvancedInspector => {
                self.advanced_inspector_open = !self.advanced_inspector_open;
                if !self.advanced_inspector_open {
                    self.filter_choices_open = false;
                }
                cx.notify();
                return;
            }
            PanelAction::ToggleFilterChoices => {
                self.filter_choices_open = !self.filter_choices_open;
                cx.notify();
                return;
            }
            PanelAction::SelectTimeUnit(unit) => {
                self.time_unit = unit;
                cx.notify();
                return;
            }
            PanelAction::SelectExportMode(mode) => {
                self.export_mode = mode;
                self.message = Some(format!(
                    "{} clip selected; no export has been requested.",
                    mode.label()
                ));
                cx.notify();
                return;
            }
            PanelAction::ExportClip => {
                PanelActivation::Request(self.controller.request_export_clip(self.export_mode))
            }
            PanelAction::CancelExport => {
                PanelActivation::Cancel(self.controller.request_cancel_export())
            }
            PanelAction::AnalyzeNativeReplay
            | PanelAction::InspectSelectedReplay
            | PanelAction::ToggleRerunLink
            | PanelAction::ToggleRerunDetails
            | PanelAction::ExportNativeReplay
            | PanelAction::CancelNativeJob => unreachable!(),
        };
        match activation {
            PanelActivation::Request(Ok(_)) => {
                self.message = self.controller.last_message().map(str::to_owned);
            }
            PanelActivation::Request(Err(error)) => self.message = Some(error.to_string()),
            PanelActivation::Draft(Ok(())) => {
                self.message = Some("Draft updated; the backend has not applied it.".into());
            }
            PanelActivation::Draft(Err(error)) => self.message = Some(error.to_string()),
            PanelActivation::Cancel(Ok(())) => {
                self.message = self.controller.last_message().map(str::to_owned);
            }
            PanelActivation::Cancel(Err(error)) => self.message = Some(error.to_string()),
        }
        self.dispatch_with_supervisor(cx);
        cx.notify();
    }

    fn begin_filter_edit(
        &mut self,
        field: ReplayFilterField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.controller.can_edit_filters() {
            return;
        }
        let Some(value) = self
            .controller
            .draft_filters()
            .and_then(|filters| field.value(filters))
        else {
            return;
        };
        self.edit_buffer = value;
        self.edit_pristine = true;
        self.skip_next_keyboard_event = false;
        self.editing_filter = Some(field);
        self.message = Some(format!(
            "Editing {}. Enter commits the draft; Escape cancels.",
            field.parameter.label()
        ));
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn filter_field_key(
        &mut self,
        field: ReplayFilterField,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.controller.can_edit_filters() {
            return;
        }
        if self.editing_filter != Some(field) {
            if event.keystroke.key.as_str() == "enter" {
                self.begin_filter_edit(field, window, cx);
            }
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                match self
                    .controller
                    .update_filter_parameter(field, &self.edit_buffer)
                {
                    Ok(()) => {
                        self.editing_filter = None;
                        self.message =
                            Some("Filter draft updated; use Apply filters to request it.".into());
                    }
                    Err(error) => self.message = Some(error.to_string()),
                }
                cx.notify();
            }
            "escape" => {
                self.editing_filter = None;
                self.message = Some("Filter parameter edit cancelled.".into());
                cx.notify();
            }
            "backspace" => {
                self.edit_buffer.pop();
                cx.notify();
            }
            value if value.len() == 1 && value.as_bytes()[0].is_ascii_digit() => {
                if self.edit_buffer.len() < 40 {
                    self.edit_buffer.push_str(value);
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    fn scrub_at_x(&mut self, x: f32, cx: &mut Context<Self>) -> Result<(), ReplayControllerError> {
        let range = self
            .controller
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline
            .sensor_time_range;
        let fraction = self.track_geometry.get().fraction(x)?;
        let sensor_time = range.sensor_time_at_fraction(fraction)?;
        let result = self.controller.update_scrub(sensor_time);
        if result.is_ok() {
            self.dispatch_with_supervisor(cx);
        }
        result
    }

    fn timeline_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let timeline = self
            .controller
            .snapshot()
            .map(|snapshot| snapshot.timeline.clone());
        let result = match event.keystroke.key.as_str() {
            "escape" if self.controller.scrubbing.is_some() => {
                self.controller.cancel_scrub().map(|_| ())
            }
            "left" => self.controller.request_step_backward().map(|_| ()),
            "right" => self.controller.request_step_forward().map(|_| ()),
            "home" => match timeline.as_ref() {
                Some(timeline) => self
                    .controller
                    .request_seek(timeline.sensor_time_range.start_us)
                    .map(|_| ()),
                None => Err(ReplayControllerError::NoTimeline),
            },
            "end" => match timeline.as_ref() {
                Some(timeline) => self
                    .controller
                    .request_seek(timeline.sensor_time_range.last_sensor_time_us())
                    .map(|_| ()),
                None => Err(ReplayControllerError::NoTimeline),
            },
            " " | "space" => match timeline.as_ref() {
                Some(timeline) => self
                    .controller
                    .request_playback(!timeline.playing)
                    .map(|_| ()),
                None => Err(ReplayControllerError::NoTimeline),
            },
            _ => return,
        };
        match result {
            Ok(_) => self.message = self.controller.last_message().map(str::to_owned),
            Err(error) => self.message = Some(error.to_string()),
        }
        self.dispatch_with_supervisor(cx);
        cx.notify();
    }

    fn gate_text(&self) -> String {
        match self.controller.gate() {
            ReplayTransportGate::ReplayOnly => "Replay-only controls are locked for this source.".into(),
            ReplayTransportGate::LiveSession => "Replay analysis is locked while a live session is active.".into(),
            ReplayTransportGate::LiveRecording => "Replay analysis is locked during live recording.".into(),
            ReplayTransportGate::Inactive => "Replay analysis is inactive until an MCAP replay is opened. Live and idle sources do not use replay transport.".into(),
            ReplayTransportGate::Connecting => "Waiting for the replay-analysis backend handshake; controls stay disabled until a validated timeline is ready.".into(),
            ReplayTransportGate::Failed => format!(
                "Replay-analysis transport failed: {}. Stop and reopen the replay to retry.",
                self.controller
                    .host_context()
                    .replay_analysis_error
                    .as_deref()
                    .unwrap_or("the backend did not provide a usable readiness handshake")
            ),
            ReplayTransportGate::Connected => self
                .controller
                .pending_dispatch_state()
                .map(|state| format!("Replay request {state}; applied state remains unchanged until a matching result."))
                .or_else(|| self.message.clone())
                .or_else(|| self.controller.last_message().map(str::to_owned))
                .unwrap_or_else(|| "Replay-analysis adapter connected.".into()),
        }
    }
}

impl Render for ReplayAnalysisPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ui_design::Palette::for_appearance(window.appearance());
        let can_request =
            self.controller.can_interact() && self.controller.pending_request().is_none();
        let snapshot = self.controller.snapshot().cloned();
        let timeline = snapshot.as_ref().map(|snapshot| &snapshot.timeline);
        let draft_filters = self.controller.draft_filters().cloned();
        let filter_validation = draft_filters.as_ref().and_then(|filters| {
            snapshot.as_ref().and_then(|snapshot| {
                filters
                    .validate(
                        snapshot.timeline.sensor_time_range.as_exclusive_range(),
                        snapshot.timeline.geometry,
                    )
                    .err()
            })
        });
        let filters_can_apply =
            can_request && self.controller.filters_dirty() && filter_validation.is_none();
        let mut filter_rows = Vec::new();
        if let Some(filters) = draft_filters.as_ref() {
            for (index, filter) in filters.filters.iter().enumerate() {
                let mut fields = Vec::new();
                match filter {
                    ReplayFilterSpec::TemporalRange(_) => fields
                        .extend([FilterParameter::TemporalStart, FilterParameter::TemporalEnd]),
                    ReplayFilterSpec::SpatialRoi(_) => fields.extend([
                        FilterParameter::RoiXMin,
                        FilterParameter::RoiYMin,
                        FilterParameter::RoiXMaxExclusive,
                        FilterParameter::RoiYMaxExclusive,
                    ]),
                    ReplayFilterSpec::Polarity(_) => {}
                    ReplayFilterSpec::PerPixelRefractory(_) => {
                        fields.push(FilterParameter::RefractoryUs)
                    }
                    ReplayFilterSpec::SpatiotemporalNeighbor(_) => fields.extend([
                        FilterParameter::NeighborWindowUs,
                        FilterParameter::NeighborRadiusPx,
                        FilterParameter::NeighborMinimum,
                    ]),
                }
                let mut row_children = vec![
                    div()
                        .id(ElementId::Name(format!("replay-filter-row-{index}").into()))
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(filter.kind().label()),
                        )
                        .child(action_button(
                            format!("replay-filter-move-up-{index}"),
                            "Move up",
                            can_request && index > 0,
                            false,
                            PanelAction::MoveFilterUp(index),
                            palette,
                            cx,
                        ))
                        .child(action_button(
                            format!("replay-filter-move-down-{index}"),
                            "Move down",
                            can_request && index + 1 < filters.filters.len(),
                            false,
                            PanelAction::MoveFilterDown(index),
                            palette,
                            cx,
                        ))
                        .child(action_button(
                            format!("replay-filter-remove-{index}"),
                            "Remove",
                            can_request,
                            false,
                            PanelAction::RemoveFilter(index),
                            palette,
                            cx,
                        )),
                ];
                if let Some(ReplayFilterSpec::Polarity(polarity)) = filters.filters.get(index) {
                    row_children.push(
                        action_button(
                            format!("replay-filter-{index}-include-on"),
                            if polarity.include_on {
                                "ON included"
                            } else {
                                "Include ON"
                            },
                            can_request,
                            polarity.include_on,
                            PanelAction::TogglePolarityOn(index),
                            palette,
                            cx,
                        )
                        .aria_description(
                            "ON polarity selection; changing it edits the draft only.",
                        ),
                    );
                    row_children.push(
                        action_button(
                            format!("replay-filter-{index}-include-off"),
                            if polarity.include_off {
                                "OFF included"
                            } else {
                                "Include OFF"
                            },
                            can_request,
                            polarity.include_off,
                            PanelAction::TogglePolarityOff(index),
                            palette,
                            cx,
                        )
                        .aria_description(
                            "OFF polarity selection; changing it edits the draft only.",
                        ),
                    );
                }
                for parameter in fields {
                    let field = ReplayFilterField { index, parameter };
                    let current = field.value(filters).unwrap_or_default();
                    let editing = self.editing_filter == Some(field);
                    let displayed = if editing {
                        self.edit_buffer.clone()
                    } else {
                        current.clone()
                    };
                    let field_id = format!("replay-filter-parameter-{index}-{}", parameter.key());
                    let edit_click = field;
                    let edit_key = field;
                    row_children.push(
                        div()
                            .id(ElementId::Name(field_id.clone().into()))
                            .accessibility_id(field_id)
                            .tab_index(0)
                            .tab_stop(can_request)
                            .role(if editing { Role::TextInput } else { Role::Button })
                            .aria_label(format!("{}: {current}", parameter.label()))
                            .aria_value(displayed.clone())
                            .aria_description(if editing {
                                "Type digits. Press Return to keep this draft value or Escape to cancel."
                            } else {
                                "Press Return or click to edit this draft parameter. Apply filters sends the typed configuration."
                            })
                            .focus_visible(|style| style.border_color(rgb(palette.accent)))
                            .min_w(px(160.))
                            .flex_1()
                            .px_2()
                            .py_2()
                            .border_1()
                            .border_color(rgb(if editing { palette.accent } else { palette.border }))
                            .rounded_md()
                            .bg(rgb(palette.inset))
                            .child(div().text_color(rgb(palette.secondary)).child(parameter.label()))
                            .child(div().child(displayed))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.begin_filter_edit(edit_click, window, cx)
                            }))
                            .on_key_down(cx.listener(move |this, event, window, cx| {
                                this.filter_field_key(edit_key, event, window, cx)
                            })),
                    );
                }
                filter_rows.push(
                    div()
                        .id(ElementId::Name(
                            format!("replay-filter-group-{index}").into(),
                        ))
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_3()
                        .border_1()
                        .border_color(rgb(palette.border))
                        .rounded_md()
                        .children(row_children),
                );
            }
        }

        let cursor_us = self.controller.displayed_cursor_us();
        let (cursor_marker, selection_marker) = timeline.map_or((None, None), |timeline| {
            let bounds = timeline.sensor_time_range;
            let cursor_us = cursor_us.unwrap_or(timeline.cursor_us);
            let cursor_ratio = bounds.fraction_at(u128::from(cursor_us));
            let selection = timeline.selection().ok().flatten().map(|range| {
                (
                    bounds.fraction_at(u128::from(range.start_us)) as f32,
                    bounds.fraction_at(range.end_us_exclusive) as f32,
                )
            });
            (Some(cursor_ratio as f32), selection)
        });
        let timeline_available = timeline.is_some();
        let timeline_label = timeline.map_or_else(
            || "Replay position unavailable".to_owned(),
            |timeline| {
                let bounds = timeline.sensor_time_range;
                let position_us = bounds.elapsed_us(cursor_us.unwrap_or(timeline.cursor_us));
                format!(
                    "{} / {}",
                    self.time_unit.format(position_us),
                    self.time_unit.format(bounds.span_us())
                )
            },
        );
        let cursor_label = timeline.map_or_else(
            || "No acknowledged cursor".to_owned(),
            |timeline| {
                let bounds = timeline.sensor_time_range;
                let position_us = bounds.elapsed_us(cursor_us.unwrap_or(timeline.cursor_us));
                format!(
                    "{} of {}",
                    self.time_unit.format(position_us),
                    self.time_unit.format(bounds.span_us())
                )
            },
        );
        let track_geometry = self.track_geometry.clone();
        let track_bounds = self.track_bounds.clone();
        let track = div()
            .id("replay-timeline-track")
            .accessibility_id("replay-timeline-track")
            .debug_selector(|| "replay-timeline-track".to_owned())
            .track_focus(&self.focus_handle)
            .tab_index(0)
            .tab_stop(can_request && timeline_available)
            .role(Role::Slider)
            .aria_label("Replay sensor-time timeline")
            .aria_value(cursor_label)
            .aria_description("Arrow keys step to event boundaries; Home and End seek to the first and last events; Space toggles replay. Dragging shows the newest target. Escape restores the starting position.")
            .when_some(timeline, |track, timeline| {
                let bounds = timeline.sensor_time_range;
                let relative_cursor = bounds.elapsed_us(cursor_us.unwrap_or(timeline.cursor_us));
                track
                    .aria_numeric_value(relative_cursor as f64)
                    .aria_min_numeric_value(0.0)
                    .aria_max_numeric_value(bounds.span_us() as f64)
            })
            .focus_visible(|style| style.border_color(rgb(palette.accent)))
            .relative()
            .w_full()
            .h(px(36.))
            .flex_shrink_0()
            .cursor_pointer()
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, _, _| {
                        track_geometry.set(TimelineTrackGeometry {
                            left: bounds.origin.x.into(),
                            width: bounds.size.width.into(),
                        });
                        track_bounds.set(Some([
                            bounds.origin.x.into(),
                            bounds.origin.y.into(),
                            bounds.size.width.into(),
                            bounds.size.height.into(),
                        ]));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(15.))
                    .h(px(6.))
                    .rounded_full()
                    .bg(rgb(palette.border)),
            )
            .when_some(selection_marker, |track, (start, end)| {
                track.child(
                    div()
                        .absolute()
                        .left(relative(start))
                        .top(px(15.))
                        .w(relative((end - start).max(0.0)))
                        .h(px(6.))
                        .rounded_full()
                        .bg(rgb(palette.accent)),
                )
            })
            .when_some(cursor_marker, |track, x| {
                track.child(
                    div()
                        .absolute()
                        .left(relative(x))
                        .ml(px(-2.))
                        .top(px(7.))
                        .w(px(4.))
                        .h(px(22.))
                        .rounded_md()
                        .bg(rgb(palette.text)),
                )
            })
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, _, cx| {
                if this.controller.begin_scrub().is_ok() {
                    let result = this.scrub_at_x(event.position.x.into(), cx);
                    this.message = result.err().map(|error| error.to_string());
                    cx.notify();
                }
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left)
                    && this.controller.scrubbing.is_some()
                {
                    if let Err(error) = this.scrub_at_x(event.position.x.into(), cx) {
                        this.message = Some(error.to_string());
                    }
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, event: &MouseUpEvent, window, cx| {
                this.finish_scrub(event.position.x.into(), window, cx);
            }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, event: &MouseUpEvent, window, cx| {
                this.finish_scrub(event.position.x.into(), window, cx);
            }))
            .on_key_down(cx.listener(|this, event, _, cx| this.timeline_key(event, cx)));

        let current = snapshot.as_ref();
        let gate = self.gate_text();
        let mut counts = Vec::new();
        if let Some(counts_value) = current.and_then(|snapshot| snapshot.filter_counts.as_ref()) {
            counts.push(format!(
                "Total · input {} · retained {} · rejected {}",
                counts_value.input_count, counts_value.retained_count, counts_value.rejected_count
            ));
            for stage in &counts_value.stages {
                counts.push(format!(
                    "{} · input {} · retained {} · rejected {}",
                    stage.filter.label(),
                    stage.input_count,
                    stage.retained_count,
                    stage.rejected_count
                ));
            }
        }

        let applied_filters_label = current.map_or_else(
            || "Applied filter chain unavailable".to_owned(),
            |snapshot| {
                if snapshot.filters.filters.is_empty() {
                    "Applied chain · pass-through (0 filters)".into()
                } else {
                    format!(
                        "Applied order · {}",
                        snapshot
                            .filters
                            .kind_order()
                            .iter()
                            .map(|kind| kind.label())
                            .collect::<Vec<_>>()
                            .join(" → ")
                    )
                }
            },
        );
        let draft_label = draft_filters.as_ref().map_or_else(
            || "Draft filter parameters unavailable".to_owned(),
            |filters| {
                if filters.filters.is_empty() {
                    "Draft order · pass-through (0 filters)".into()
                } else {
                    format!(
                        "Draft order · {}",
                        filters
                            .kind_order()
                            .iter()
                            .map(|kind| kind.label())
                            .collect::<Vec<_>>()
                            .join(" → ")
                    )
                }
            },
        );
        let out_point = timeline.and_then(|timeline| timeline.out_point_us_exclusive);
        let in_point = timeline.and_then(|timeline| timeline.in_point_us);
        let selected_range = timeline.and_then(|timeline| timeline.selection().ok().flatten());
        let derived_export_ready = current.is_some_and(|snapshot| {
            !snapshot.filters.filters.is_empty() && !self.controller.filters_dirty()
        });
        let export_enabled = can_request
            && selected_range.is_some()
            && !self.controller.host.export_directory.as_os_str().is_empty()
            && (self.export_mode == ClipExportMode::OriginalEvents || derived_export_ready);
        let native_job_active = self.native_event_job_snapshot.status.is_active();
        let native_job_enabled = self.native_job_enabled();
        let native_job_status = match &self.native_event_job_snapshot.status {
            native_event_job::NativeEventJobStatus::Idle => String::new(),
            native_event_job::NativeEventJobStatus::Starting => "Starting event processing…".into(),
            native_event_job::NativeEventJobStatus::Running {
                stage,
                percent,
                completed_bytes,
                total_bytes,
            } => {
                let label = match stage.as_str() {
                    "validate" => "Validating MCAP and source identity",
                    "export" => "Writing event and trigger arrays",
                    "analyze" => "Building Rerun event views",
                    "finalize" => "Finalizing and syncing output",
                    _ => stage,
                };
                let progress = percent.map_or_else(
                    || format!("{completed_bytes} / {total_bytes} bytes"),
                    |percent| format!("{percent}% · {completed_bytes} / {total_bytes} bytes"),
                );
                format!("{label} · {progress}")
            }
            native_event_job::NativeEventJobStatus::CancelRequested => {
                "Cancellation requested; waiting for cleanup.".into()
            }
            native_event_job::NativeEventJobStatus::Completed { summary } => {
                format!("Completed · {summary}")
            }
            native_event_job::NativeEventJobStatus::Cancelled { message } => {
                format!("Cancelled · {message}")
            }
            native_event_job::NativeEventJobStatus::Failed { message } => {
                format!("Failed · {message}")
            }
        };
        let native_job_is_export = self.native_event_job_snapshot.kind
            == Some(native_event_job::NativeEventJobKind::ExportArrays);
        let rerun_error = if native_job_is_export {
            None
        } else if let native_event_job::NativeEventJobStatus::Failed { message } =
            &self.native_event_job_snapshot.status
        {
            Some(message.clone())
        } else if let crate::rerun_link::LinkStatus::Waiting(message) = self.rerun_link.status() {
            Some(message)
        } else {
            None
        };
        let rerun_coverage = match self.native_event_job_snapshot.kind {
            Some(native_event_job::NativeEventJobKind::InspectInterval { .. }) => format!(
                "Selected interval · Exact event rows · Capacity {MAX_DISPLAYED_EVENTS_PER_POLARITY} per polarity"
            ),
            _ => format!(
                "Whole recording · Event rows 1:{OVERVIEW_STRIDE} per polarity · Unsampled counts"
            ),
        };
        let rerun_source = self.native_source_path.as_ref().map_or_else(
            || "No recording selected".to_owned(),
            |path| path.display().to_string(),
        );
        let rerun_details = rerun_details_text(self.native_event_job_snapshot.kind, &rerun_source);
        let export_pending = self.controller.pending_request().is_some_and(|request| {
            matches!(&request.operation, ReplayOperation::ExportClip { .. })
        });
        let export_cancel_requested = self.controller.export_cancel_requested();
        let export_progress_row = self.controller.export_progress().cloned().map(|progress| {
            let mut row = div()
                .id("replay-export-progress")
                .role(Role::Status)
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .gap_2()
                .text_color(rgb(palette.secondary))
                .child(format!(
                    "Export stream · input {} events/{} triggers · selected {} events/{} triggers · {} decoded bytes · {} payload bytes",
                    progress.input_events,
                    progress.input_triggers,
                    progress.selected_events,
                    progress.selected_triggers,
                    progress.decoded_sensor_bytes,
                    progress.output_payload_bytes
                ));
            if export_pending {
                row = row.child(action_button(
                    "replay-export-cancel",
                    if export_cancel_requested { "Cancellation requested" } else { "Cancel export" },
                    self.controller.can_cancel_export(),
                    false,
                    PanelAction::CancelExport,
                    palette,
                    cx,
                ));
            }
            row
        });
        let export_mode_hint = match self.export_mode {
            ClipExportMode::OriginalEvents => {
                "Original Events passes empty filter_specs to recording_clips and preserves the source event stream."
            }
            ClipExportMode::FilteredDerived if self.controller.filters_dirty() => {
                "Apply the filter draft before requesting a filtered derived clip."
            }
            ClipExportMode::FilteredDerived if !derived_export_ready => {
                "Filtered Derived requires a nonempty applied pcap-n51.17 filter chain."
            }
            ClipExportMode::FilteredDerived => {
                "Filtered Derived passes the applied pcap-n51.17 filter dataclasses after half-open range clipping."
            }
        };
        let filter_controls = vec![
            action_button(
                ReplayFilterKind::TemporalRange.add_element_id(),
                "Add temporal range",
                can_request
                    && draft_filters.as_ref().is_some_and(|filters| {
                        !filters
                            .filters
                            .iter()
                            .any(|filter| filter.kind() == ReplayFilterKind::TemporalRange)
                    }),
                false,
                PanelAction::AddFilter(ReplayFilterKind::TemporalRange),
                palette,
                cx,
            ),
            action_button(
                ReplayFilterKind::SpatialRoi.add_element_id(),
                "Add spatial ROI",
                can_request
                    && draft_filters.as_ref().is_some_and(|filters| {
                        !filters
                            .filters
                            .iter()
                            .any(|filter| filter.kind() == ReplayFilterKind::SpatialRoi)
                    }),
                false,
                PanelAction::AddFilter(ReplayFilterKind::SpatialRoi),
                palette,
                cx,
            ),
            action_button(
                ReplayFilterKind::Polarity.add_element_id(),
                "Add polarity",
                can_request
                    && draft_filters.as_ref().is_some_and(|filters| {
                        !filters
                            .filters
                            .iter()
                            .any(|filter| filter.kind() == ReplayFilterKind::Polarity)
                    }),
                false,
                PanelAction::AddFilter(ReplayFilterKind::Polarity),
                palette,
                cx,
            ),
            action_button(
                ReplayFilterKind::PerPixelRefractory.add_element_id(),
                "Add per-pixel refractory",
                can_request
                    && draft_filters.as_ref().is_some_and(|filters| {
                        !filters
                            .filters
                            .iter()
                            .any(|filter| filter.kind() == ReplayFilterKind::PerPixelRefractory)
                    }),
                false,
                PanelAction::AddFilter(ReplayFilterKind::PerPixelRefractory),
                palette,
                cx,
            ),
            action_button(
                ReplayFilterKind::SpatiotemporalNeighbor.add_element_id(),
                "Add spatiotemporal neighbor",
                can_request
                    && draft_filters.as_ref().is_some_and(|filters| {
                        !filters
                            .filters
                            .iter()
                            .any(|filter| filter.kind() == ReplayFilterKind::SpatiotemporalNeighbor)
                    }),
                false,
                PanelAction::AddFilter(ReplayFilterKind::SpatiotemporalNeighbor),
                palette,
                cx,
            ),
        ];
        if filter_rows.is_empty() {
            filter_rows.push(
                div()
                    .id("replay-filter-empty")
                    .w_full()
                    .text_color(rgb(palette.secondary))
                    .child("No filters configured. The producer's default is an empty pass-through chain."),
            );
        }
        let export_modes = vec![
            action_button(
                "replay-export-mode-original",
                "Original Events",
                can_request,
                self.export_mode == ClipExportMode::OriginalEvents,
                PanelAction::SelectExportMode(ClipExportMode::OriginalEvents),
                palette,
                cx,
            ),
            action_button(
                "replay-export-mode-derived",
                "Filtered Derived",
                can_request,
                self.export_mode == ClipExportMode::FilteredDerived,
                PanelAction::SelectExportMode(ClipExportMode::FilteredDerived),
                palette,
                cx,
            ),
        ];
        let timeline_summary = timeline.map_or_else(
            || "Sensor-time range unavailable".to_owned(),
            |timeline| format_bounds(timeline.sensor_time_range),
        );
        let cursor_summary = timeline.map_or_else(
            || "Unavailable".to_owned(),
            |timeline| timeline.cursor_us.to_string(),
        );
        let applied_cursor_label = timeline.map_or_else(
            || "Applied · unavailable".to_owned(),
            |timeline| {
                format!(
                    "Applied · {}",
                    self.time_unit
                        .format(timeline.sensor_time_range.elapsed_us(timeline.cursor_us))
                )
            },
        );
        let range_summary = selected_range.map_or_else(
            || "No in/out clip range selected".to_owned(),
            |range| {
                let start_us = u128::from(range.start_us);
                let end_us = range.end_us_exclusive;
                let bounds = timeline.map(|timeline| timeline.sensor_time_range);
                format!(
                    "Selected · {}–{} · length {}",
                    self.time_unit.format(
                        bounds.map_or_else(
                            || start_us,
                            |bounds| bounds.elapsed_boundary_us(start_us),
                        )
                    ),
                    self.time_unit.format(
                        bounds.map_or_else(|| end_us, |bounds| bounds.elapsed_boundary_us(end_us),)
                    ),
                    self.time_unit.format(end_us.saturating_sub(start_us))
                )
            },
        );
        let in_point_summary = in_point.map_or_else(
            || "Not set".into(),
            |time| {
                let elapsed = timeline.map_or_else(
                    || u128::from(time),
                    |timeline| timeline.sensor_time_range.elapsed_us(time),
                );
                self.time_unit.format(elapsed)
            },
        );
        let out_point_summary = out_point.map_or_else(
            || "Not set".into(),
            |time| {
                let elapsed = timeline.map_or_else(
                    || time,
                    |timeline| timeline.sensor_time_range.elapsed_boundary_us(time),
                );
                format!("{} (exclusive)", self.time_unit.format(elapsed))
            },
        );
        let technical_details = format!(
            "Sensor bounds · {timeline_summary}\nCursor · {} µs\nClip selection · {}",
            cursor_summary,
            selected_range.map_or_else(|| "not set".into(), format_range)
        );
        let export_destination = self
            .controller
            .export_destination(self.export_mode)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "Select an in/out range to preview the export destination.".into());
        let scrub_latency = self
            .controller
            .last_scrub_paint_latency()
            .map(|latency| format!("Seek-to-paint · {} ms", latency.as_millis()));
        let status = self.message.clone().unwrap_or(gate);
        let show_status = self.controller.gate() != ReplayTransportGate::Connected
            || self.message.is_some()
            || self.controller.last_message().is_some();

        let native_tools = div()
            .id("replay-native-event-tools")
            .debug_selector(|| "replay-native-event-tools".to_owned())
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .id("replay-native-event-heading")
                            .role(Role::Heading)
                            .aria_level(3)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Rerun"),
                    )
                    .child(
                        div()
                            .id("replay-rerun-clock-status")
                            .debug_selector(|| "replay-rerun-clock-status".to_owned())
                            .role(Role::Status)
                            .text_color(rgb(if rerun_error.is_some() {
                                palette.danger
                            } else {
                                palette.secondary
                            }))
                            .child(self.rerun_status_label()),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(action_button(
                        "replay-native-analysis",
                        "Open in Rerun",
                        native_job_enabled,
                        false,
                        PanelAction::AnalyzeNativeReplay,
                        palette,
                        cx,
                    ))
                    .child(action_button(
                        "replay-native-selected-observation",
                        "Open selection",
                        native_job_enabled && selected_range.is_some(),
                        false,
                        PanelAction::InspectSelectedReplay,
                        palette,
                        cx,
                    ))
                    .child(action_button(
                        "replay-rerun-link",
                        if self.rerun_link.enabled() {
                            "Unlink playback"
                        } else {
                            "Link playback"
                        },
                        self.native_event_job_snapshot.viewer_endpoint.is_some()
                            && timeline.is_some(),
                        self.rerun_link.enabled(),
                        PanelAction::ToggleRerunLink,
                        palette,
                        cx,
                    ))
                    .child(action_button(
                        "replay-rerun-details-toggle",
                        if self.rerun_details_open {
                            "Hide details"
                        } else {
                            "Details"
                        },
                        true,
                        self.rerun_details_open,
                        PanelAction::ToggleRerunDetails,
                        palette,
                        cx,
                    ))
                    .when(native_job_active && !native_job_is_export, |row| {
                        row.child(action_button(
                            "replay-native-cancel",
                            if matches!(
                                &self.native_event_job_snapshot.status,
                                native_event_job::NativeEventJobStatus::CancelRequested
                            ) {
                                "Cancelling…"
                            } else {
                                "Cancel opening"
                            },
                            !matches!(
                                &self.native_event_job_snapshot.status,
                                native_event_job::NativeEventJobStatus::CancelRequested
                            ),
                            false,
                            PanelAction::CancelNativeJob,
                            palette,
                            cx,
                        ))
                    }),
            )
            .child(
                div()
                    .id("replay-rerun-coverage")
                    .w_full()
                    .min_w_0()
                    .text_color(rgb(palette.secondary))
                    .child(rerun_coverage),
            )
            .when_some(rerun_error, |tools, message| {
                tools.child(
                    div()
                        .id("replay-native-job-status")
                        .debug_selector(|| "replay-native-job-status".to_owned())
                        .role(Role::Status)
                        .aria_label("Rerun error")
                        .w_full()
                        .min_w_0()
                        .text_color(rgb(palette.danger))
                        .child(message),
                )
            })
            .when(self.rerun_details_open, |tools| {
                tools.child(
                    div()
                        .id("replay-rerun-details")
                        .debug_selector(|| "replay-rerun-details".to_owned())
                        .w_full()
                        .min_w_0()
                        .max_h(px(128.))
                        .overflow_y_scroll()
                        .font_family(ui_design::METRIC_FONT_FAMILY)
                        .text_size(px(ui_design::METRIC_FONT_SIZE))
                        .line_height(px(18.))
                        .text_color(rgb(palette.secondary))
                        .child(rerun_details)
                        .when(
                            !self.native_event_job_snapshot.diagnostics.is_empty(),
                            |details| {
                                details.child(self.native_event_job_snapshot.diagnostics.clone())
                            },
                        ),
                )
            })
            .child(
                div()
                    .id("replay-native-array-export")
                    .debug_selector(|| "replay-native-array-export".to_owned())
                    .w_full()
                    .min_w_0()
                    .border_t_1()
                    .border_color(rgb(palette.border))
                    .pt_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Event arrays"),
                            )
                            .child(action_button(
                                "replay-native-export",
                                "Export arrays",
                                self.native_export_enabled(),
                                false,
                                PanelAction::ExportNativeReplay,
                                palette,
                                cx,
                            ))
                            .when(native_job_active && native_job_is_export, |row| {
                                row.child(action_button(
                                    "replay-native-cancel",
                                    "Cancel export",
                                    !matches!(
                                        &self.native_event_job_snapshot.status,
                                        native_event_job::NativeEventJobStatus::CancelRequested
                                    ),
                                    false,
                                    PanelAction::CancelNativeJob,
                                    palette,
                                    cx,
                                ))
                            }),
                    )
                    .when(native_job_is_export, |exports| {
                        exports
                            .child(
                                div()
                                    .id("replay-native-export-status")
                                    .role(Role::Status)
                                    .w_full()
                                    .min_w_0()
                                    .text_color(rgb(
                                        if matches!(
                                            &self.native_event_job_snapshot.status,
                                            native_event_job::NativeEventJobStatus::Failed { .. }
                                        ) {
                                            palette.danger
                                        } else {
                                            palette.secondary
                                        },
                                    ))
                                    .child(native_job_status),
                            )
                            .when_some(
                                self.native_event_job_snapshot.destination.as_ref(),
                                |exports, path| {
                                    exports.child(
                                        div().w_full().min_w_0().child(path.display().to_string()),
                                    )
                                },
                            )
                    }),
            );

        let time_unit_controls = div()
            .id("replay-time-units")
            .aria_label("Replay time display units")
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .children(
                ReplayTimeUnit::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(index, unit)| {
                        action_button(
                            unit.element_id(),
                            unit.label(),
                            true,
                            self.time_unit == unit,
                            PanelAction::SelectTimeUnit(unit),
                            palette,
                            cx,
                        )
                        .track_focus(&self.time_unit_focus[index])
                        .aria_label(unit.accessible_label())
                        .aria_description(if self.time_unit == unit {
                            "Selected"
                        } else {
                            "Not selected"
                        })
                        .min_h(px(28.))
                        .py(px(0.))
                    }),
            );

        div()
            .id("replay-analysis-panel")
            .aria_label("Replay timeline and clip controls")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .border_1()
            .border_color(rgb(palette.border))
            .rounded_lg()
            .bg(rgb(palette.surface))
            .text_color(rgb(palette.text))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("replay-time-range")
                            .aria_label("Replay position and source duration")
                            .w(px(244.))
                            .h(px(48.))
                            .flex()
                            .flex_col()
                            .overflow_y_scroll()
                            .flex_shrink_0()
                            .font_family(ui_design::METRIC_FONT_FAMILY)
                            .text_size(px(ui_design::METRIC_FONT_SIZE))
                            .line_height(px(20.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(timeline_label)
                            .child(time_unit_controls),
                    )
                    .child(action_button(
                        "replay-step-back",
                        "Step back",
                        can_request
                            && timeline
                                .and_then(|timeline| timeline.previous_step_target_us)
                                .is_some(),
                        false,
                        PanelAction::StepBackward,
                        palette,
                        cx,
                    ))
                    .child(action_button(
                        "replay-play-pause",
                        timeline.map_or(
                            "Play",
                            |timeline| if timeline.playing { "Pause" } else { "Play" },
                        ),
                        can_request && timeline_available,
                        true,
                        PanelAction::TogglePlayback,
                        palette,
                        cx,
                    ))
                    .child(action_button(
                        "replay-step-forward",
                        "Step forward",
                        can_request
                            && timeline
                                .and_then(|timeline| timeline.next_step_target_us)
                                .is_some(),
                        false,
                        PanelAction::StepForward,
                        palette,
                        cx,
                    )),
            )
            .child(track)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(action_button(
                        "replay-in-point",
                        "Set in",
                        can_request && timeline_available,
                        false,
                        PanelAction::SetInPoint,
                        palette,
                        cx,
                    ))
                    .child(action_button(
                        "replay-out-point",
                        "Set out",
                        can_request && timeline_available,
                        false,
                        PanelAction::SetOutPoint,
                        palette,
                        cx,
                    ))
                    .child(action_button(
                        "replay-clear-range",
                        "Clear selection",
                        can_request
                            && timeline.is_some_and(|timeline| {
                                timeline.in_point_us.is_some()
                                    || timeline.out_point_us_exclusive.is_some()
                            }),
                        false,
                        PanelAction::ClearRange,
                        palette,
                        cx,
                    ))
                    .child(action_button(
                        "replay-advanced-inspector-toggle",
                        if self.advanced_inspector_open {
                            "Fewer tools"
                        } else {
                            "More tools"
                        },
                        true,
                        self.advanced_inspector_open,
                        PanelAction::ToggleAdvancedInspector,
                        palette,
                        cx,
                    )),
            )
            .child(
                div()
                    .id("replay-selected-range")
                    .w_full()
                    .min_w_0()
                    .h(px(20.))
                    .flex_shrink_0()
                    .overflow_y_scroll()
                    .font_family(ui_design::METRIC_FONT_FAMILY)
                    .text_size(px(ui_design::METRIC_FONT_SIZE))
                    .text_color(rgb(palette.secondary))
                    .child(range_summary),
            )
            .child(
                div()
                    .id("replay-transport-status")
                    .role(Role::Status)
                    .aria_label("Replay analysis transport status")
                    .w_full()
                    .min_w_0()
                    .h(px(24.))
                    .flex_shrink_0()
                    .overflow_y_scroll()
                    .line_height(px(20.))
                    .text_color(rgb(if self.controller.can_interact() {
                        palette.secondary
                    } else {
                        palette.danger
                    }))
                    .child(if show_status { status } else { String::new() }),
            )
            .when(self.advanced_inspector_open, |panel| {
                panel.child(
                    div()
                        .id("replay-advanced-inspector")
                        .debug_selector(|| "replay-advanced-inspector".to_owned())
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_3()
                        .bg(rgb(palette.inset))
                        .border_1()
                        .border_color(rgb(palette.border))
                        .rounded_md()
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .child(native_tools)
                        .child(
                            div()
                                .id("replay-export-heading")
                                .role(Role::Heading)
                                .aria_level(3)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Export selected clip"),
                        )
                        .child(div().text_color(rgb(palette.secondary)).child(
                            "Save the selected interval as a new MCAP. The source stays unchanged.",
                        ))
                        .child(
                            div()
                                .id("replay-export-destination")
                                .w_full()
                                .min_w_0()
                                .font_family(ui_design::METRIC_FONT_FAMILY)
                                .text_size(px(ui_design::METRIC_FONT_SIZE))
                                .text_color(rgb(palette.secondary))
                                .child(format!("Destination · {export_destination}")),
                        )
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .children(export_modes),
                        )
                        .child(action_button(
                            "replay-export-clip",
                            "Export clip",
                            export_enabled,
                            true,
                            PanelAction::ExportClip,
                            palette,
                            cx,
                        ))
                        .when_some(export_progress_row, |inspector, row| inspector.child(row))
                        .when(
                            export_pending && self.controller.export_progress().is_none(),
                            |inspector| {
                                inspector.child(
                                    div()
                                        .id("replay-export-preparing")
                                        .role(Role::Status)
                                        .text_color(rgb(palette.secondary))
                                        .child("Preparing clip export…"),
                                )
                            },
                        )
                        .child(
                            div()
                                .id("replay-filter-heading")
                                .role(Role::Heading)
                                .aria_level(3)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Analysis filters"),
                        )
                        .child(
                            div()
                                .text_color(rgb(palette.secondary))
                                .child(applied_filters_label),
                        )
                        .child(div().text_color(rgb(palette.secondary)).child(draft_label))
                        .child(action_button(
                            "replay-filter-add-toggle",
                            if self.filter_choices_open {
                                "Choose a filter type"
                            } else {
                                "Add filter…"
                            },
                            can_request && draft_filters.is_some(),
                            self.filter_choices_open,
                            PanelAction::ToggleFilterChoices,
                            palette,
                            cx,
                        ))
                        .when(self.filter_choices_open, |inspector| {
                            inspector.child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_wrap()
                                    .gap_2()
                                    .children(filter_controls),
                            )
                        })
                        .child(
                            div()
                                .id("replay-filter-chain")
                                .w_full()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .children(filter_rows),
                        )
                        .when_some(filter_validation, |inspector, error| {
                            inspector.child(
                                div()
                                    .w_full()
                                    .text_color(rgb(palette.danger))
                                    .child(format!("Draft validation · {error}")),
                            )
                        })
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(action_button(
                                    "replay-filter-apply",
                                    "Apply filters",
                                    filters_can_apply,
                                    true,
                                    PanelAction::ApplyFilters,
                                    palette,
                                    cx,
                                ))
                                .child(action_button(
                                    "replay-filter-reset",
                                    "Reset · pass-through",
                                    can_request,
                                    false,
                                    PanelAction::ResetFilters,
                                    palette,
                                    cx,
                                ))
                                .child(action_button(
                                    "replay-filter-bypass",
                                    if current.is_some_and(|snapshot| snapshot.filters_bypassed) {
                                        "Resume filters"
                                    } else {
                                        "Bypass filters"
                                    },
                                    can_request && current.is_some(),
                                    current.is_some_and(|snapshot| snapshot.filters_bypassed),
                                    PanelAction::ToggleBypass,
                                    palette,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .id("replay-filter-counts")
                                .w_full()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .text_color(rgb(palette.secondary))
                                .child("Filter counts · input / retained / rejected")
                                .children(
                                    counts
                                        .into_iter()
                                        .map(|line| div().w_full().min_w_0().child(line)),
                                ),
                        )
                        .child(
                            div()
                                .id("replay-technical-heading")
                                .role(Role::Heading)
                                .aria_level(3)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Technical details"),
                        )
                        .child(
                            div()
                                .id("replay-technical-details")
                                .w_full()
                                .min_w_0()
                                .font_family(ui_design::METRIC_FONT_FAMILY)
                                .text_size(px(ui_design::METRIC_FONT_SIZE))
                                .line_height(px(18.))
                                .text_color(rgb(palette.secondary))
                                .child(technical_details),
                        )
                        .child(
                            div()
                                .id("replay-cursor-time")
                                .font_family(ui_design::METRIC_FONT_FAMILY)
                                .text_color(rgb(palette.secondary))
                                .child(applied_cursor_label),
                        )
                        .when_some(scrub_latency, |inspector, latency| {
                            inspector.child(
                                div()
                                    .id("replay-scrub-latency")
                                    .text_color(rgb(palette.secondary))
                                    .child(latency),
                            )
                        })
                        .child(div().text_color(rgb(palette.secondary)).child(format!(
                            "In · {in_point_summary} · Out · {out_point_summary}"
                        )))
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_color(rgb(palette.secondary))
                                .child(export_mode_hint),
                        ),
                )
            })
    }
}

impl Drop for ReplayAnalysisPanel {
    fn drop(&mut self) {
        let _ = self.native_event_job.cancel();
    }
}

impl ReplayAnalysisPanel {
    fn finish_scrub(&mut self, x: f32, _window: &mut Window, cx: &mut Context<Self>) {
        if self.controller.scrubbing.is_none() {
            return;
        }
        if self.controller.can_interact() {
            if let Err(error) = self.scrub_at_x(x, cx) {
                self.message = Some(error.to_string());
            }
        }
        match self.controller.release_scrub() {
            Ok(Some(_)) => self.message = self.controller.last_message().map(str::to_owned),
            Ok(None) => {}
            Err(error) => self.message = Some(error.to_string()),
        }
        self.dispatch_with_supervisor(cx);
        cx.notify();
    }
}

fn action_button(
    id: impl Into<String>,
    label: impl Into<String>,
    enabled: bool,
    selected: bool,
    action: PanelAction,
    palette: ui_design::Palette,
    cx: &mut Context<ReplayAnalysisPanel>,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    let id = id.into();
    let accessibility_id = id.clone();
    let debug_id = id.clone();
    let stable_width = match action {
        PanelAction::TogglePlayback => Some(80.),
        PanelAction::StepBackward => Some(104.),
        PanelAction::StepForward => Some(112.),
        PanelAction::ToggleAdvancedInspector => Some(112.),
        PanelAction::SelectTimeUnit(ReplayTimeUnit::Clock) => Some(68.),
        PanelAction::SelectTimeUnit(_) => Some(44.),
        _ => None,
    };
    let background = if !enabled {
        palette.disabled
    } else if selected {
        palette.accent
    } else {
        palette.surface
    };
    let foreground = if !enabled {
        palette.disabled_text
    } else if selected {
        palette.on_accent
    } else {
        palette.text
    };
    div()
        .id(ElementId::Name(id.into()))
        .debug_selector(move || debug_id.clone())
        .accessibility_id(accessibility_id)
        .tab_index(0)
        .tab_stop(enabled)
        .role(Role::Button)
        .aria_label(label.clone())
        .aria_keyshortcuts("Enter, Space")
        .focus_visible(|style| {
            style.border_color(rgb(if selected {
                palette.on_accent
            } else {
                palette.accent
            }))
        })
        .min_h(px(38.))
        .when_some(stable_width, |button, width| {
            button.w(px(width)).flex_shrink_0()
        })
        .flex()
        .items_center()
        .justify_center()
        .px_3()
        .py_2()
        .rounded_md()
        .border_2()
        .border_color(rgb(if selected && enabled {
            palette.accent
        } else {
            palette.control_border
        }))
        .bg(rgb(background))
        .text_color(rgb(foreground))
        .font_weight(FontWeight::MEDIUM)
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|style| style.border_color(rgb(palette.accent)))
        })
        .child(label)
        .on_click(cx.listener(move |this, _, _, cx| {
            if enabled {
                this.activate(action, cx);
            }
        }))
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
            if enabled
                && !event.is_held
                && matches!(event.keystroke.key.as_str(), "enter" | "space")
            {
                this.activate(action, cx);
                cx.stop_propagation();
            }
        }))
}

fn format_range(range: SensorTimeRange) -> String {
    format!("[{}, {}) µs", range.start_us, range.end_us_exclusive)
}

fn format_relative_time(elapsed_us: u128) -> String {
    let total_seconds = elapsed_us / 1_000_000;
    let milliseconds = (elapsed_us % 1_000_000) / 1_000;
    let seconds = total_seconds % 60;
    let minutes = (total_seconds / 60) % 60;
    let hours = total_seconds / 3_600;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}.{milliseconds:03}")
    } else {
        format!("{minutes:02}:{seconds:02}.{milliseconds:03}")
    }
}

fn format_bounds(bounds: SensorTimeBounds) -> String {
    format!(
        "[{}, {}] µs inclusive",
        bounds.start_us, bounds.end_us_inclusive
    )
}

fn clip_output_path(
    input_path: &std::path::Path,
    output_directory: &std::path::Path,
    range: SensorTimeRange,
    mode: ClipExportMode,
    generation: ReplaySessionGeneration,
    request_id: ReplayRequestId,
) -> PathBuf {
    let stem = input_path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "replay".into());
    output_directory.join(format!(
        "{stem}-clip-{}-{}-{}-g{}-r{}.mcap",
        range.start_us,
        range.end_us_exclusive,
        mode.producer_clip_type(),
        generation.0,
        request_id.0
    ))
}

fn rerun_details_text(kind: Option<native_event_job::NativeEventJobKind>, source: &str) -> String {
    match kind {
        Some(native_event_job::NativeEventJobKind::InspectInterval {
            start_us,
            end_us_exclusive,
        }) => format!(
            "Source · {source}\nSensor interval · [{start_us}, {end_us_exclusive}) µs\nRaw rows · Exact events, stride 1, capacity {MAX_DISPLAYED_EVENTS_PER_POLARITY} per polarity and {MAX_DISPLAYED_TRIGGER_EDGES} trigger edges; exceeding capacity fails visibly\nTemporal selection · 50 ms cursor-relative window on sensor_time selecting logged event rows, not summed snapshots\nAxes · x/y sensor pixels, z relative milliseconds\nRerun reads the original file. Display transformations are not physical measurements."
        ),
        _ => format!(
            "Source · {source}\nRaw rows · Every {OVERVIEW_STRIDE}th event per polarity across the whole recording\nCounts and rates · All decoded events in each 50 ms window\nTemporal selection · 50 ms cursor-relative window on sensor_time selecting logged event rows, not summed snapshots\nRerun reads the original file. Display transformations are not physical measurements."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    fn snapshot() -> ReplayAnalysisSnapshot {
        ReplayAnalysisSnapshot {
            timeline: ReplayTimelineDescriptor {
                source_path: PathBuf::from("/recordings/source.mcap"),
                sensor_time_range: SensorTimeBounds::new(100, 300).unwrap(),
                cursor_us: 200,
                playing: false,
                in_point_us: None,
                out_point_us_exclusive: None,
                previous_step_target_us: Some(180),
                next_step_target_us: Some(220),
                geometry: SensorGeometry {
                    width: 1280,
                    height: 720,
                },
            },
            filters: ReplayFilterChain::empty(),
            filters_bypassed: false,
            filter_counts: None,
        }
    }

    fn controller() -> ReplayAnalysisController {
        let mut controller = ReplayAnalysisController::default();
        controller.set_host_context(ReplayHostContext {
            source: Source::Replay,
            live_session_active: false,
            live_recording_active: false,
            replay_session_active: true,
            source_generation: Some(1),
            replay_analysis_error: None,
            export_directory: PathBuf::from("/exports"),
            recording_active: false,
        });
        assert!(
            controller
                .accept_timeline(ReplaySessionGeneration(3), snapshot())
                .unwrap()
        );
        controller
    }

    fn press_and_release_keys(window_cx: &mut gpui::VisualTestContext, keys: &str) {
        for key in keys.split_whitespace() {
            let keystroke = gpui::Keystroke::parse(key).unwrap();
            window_cx.simulate_event(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            window_cx.simulate_event(gpui::KeyUpEvent { keystroke });
            window_cx.update(|window, app| window.draw(app).clear(app));
        }
    }

    fn clip_receipt(
        request: &ReplayAnalysisRequest,
        applied_filters_json: &str,
    ) -> ClipExportReceipt {
        let ReplayOperation::ExportClip {
            range,
            mode,
            output_path,
            ..
        } = &request.operation
        else {
            panic!("expected a typed clip-export request")
        };
        ClipExportReceipt {
            input_identity: ClipInputIdentity {
                path: request.input_path.clone(),
                device: 1,
                inode: 2,
                size_bytes: 4096,
                modified_ns: 3,
                capture_id: "fixture-capture".into(),
            },
            output_path: output_path.clone(),
            start_sensor_time_us: range.start_us,
            end_sensor_time_us_exclusive: range.end_us_exclusive,
            clip_type: *mode,
            events_written: 24,
            triggers_written: 2,
            decoded_sensor_bytes: 384,
            output_payload_bytes: 128,
            output_file_bytes: 256,
            applied_filters_json: applied_filters_json.into(),
        }
    }

    fn dispatched_request(controller: &mut ReplayAnalysisController) -> ReplayAnalysisRequest {
        let mut requests = controller.take_requests();
        assert_eq!(requests.len(), 1);
        let request = requests.remove(0);
        assert!(controller.mark_dispatched(request.generation, request.request_id));
        request
    }

    fn applied(
        controller: &mut ReplayAnalysisController,
        request: &ReplayAnalysisRequest,
        snapshot: ReplayAnalysisSnapshot,
    ) -> bool {
        controller.receive_result(ReplayAnalysisResult {
            generation: request.generation,
            request_id: request.request_id,
            outcome: ReplayAnalysisOutcome::Applied {
                snapshot,
                temporal_state_reset: request.operation.requires_temporal_reset(),
            },
        })
    }

    #[test]
    fn half_open_sensor_time_supports_the_uint64_exclusive_end() {
        let range = SensorTimeRange::new(u64::MAX - 1, SENSOR_TIME_END_EXCLUSIVE_MAX).unwrap();
        assert!(range.contains(u64::MAX - 1));
        assert!(range.contains(u64::MAX));
        assert!(!range.contains_boundary(u128::from(u64::MAX) - 2));
        assert!(range.contains_boundary(SENSOR_TIME_END_EXCLUSIVE_MAX));
        assert_eq!(range.last_sensor_time_us(), u64::MAX);
        assert!(SensorTimeRange::new(20, 20).is_err());
        assert!(SensorTimeRange::new(20, SENSOR_TIME_END_EXCLUSIVE_MAX + 1).is_err());
    }

    #[test]
    fn playing_preview_updates_the_display_without_rewriting_acknowledged_state() {
        let mut controller = controller();
        let mut playing = snapshot();
        playing.timeline.playing = true;
        controller
            .accept_timeline(ReplaySessionGeneration(3), playing)
            .unwrap();
        assert!(controller.preview_frame_painted(1, 235));
        assert_eq!(controller.snapshot().unwrap().timeline.cursor_us, 200);
        assert!(!controller.preview_frame_painted(1, 245));
        assert!(!controller.preview_frame_painted(2, 301));
    }

    #[test]
    fn sparse_scrub_acknowledgement_releases_the_latest_target_without_an_exact_event() {
        let mut controller = controller();
        controller.begin_scrub().unwrap();
        controller.update_scrub(141).unwrap();
        let first = dispatched_request(&mut controller);
        controller.update_scrub(261).unwrap();
        let mut first_snapshot = snapshot();
        first_snapshot.timeline.cursor_us = 141;
        first_snapshot.timeline.previous_step_target_us = Some(120);
        first_snapshot.timeline.next_step_target_us = Some(160);
        assert!(applied(&mut controller, &first, first_snapshot));
        let next = dispatched_request(&mut controller);
        assert_eq!(
            next.operation,
            ReplayOperation::Seek {
                sensor_time_us: 261,
                reset_temporal_state: true,
            }
        );
        controller.release_scrub().unwrap();
        assert!(!controller.preview_frame_painted(1, 140));
        let mut final_snapshot = snapshot();
        final_snapshot.timeline.cursor_us = 261;
        final_snapshot.timeline.previous_step_target_us = Some(240);
        final_snapshot.timeline.next_step_target_us = Some(280);
        assert!(applied(&mut controller, &next, final_snapshot));
        assert_eq!(controller.snapshot().unwrap().timeline.cursor_us, 261);
        assert!(controller.pending_request().is_none());
        assert_eq!(controller.scrub_target_us(), None);
        assert!(controller.last_scrub_paint_latency().is_none());
    }

    #[test]
    fn relative_replay_time_keeps_millisecond_digits_stable_across_unit_boundaries() {
        assert_eq!(format_relative_time(0), "00:00.000");
        assert_eq!(format_relative_time(59_999_999), "00:59.999");
        assert_eq!(format_relative_time(60_000_000), "01:00.000");
        assert_eq!(format_relative_time(3_600_000_000), "01:00:00.000");
    }

    #[test]
    fn selectable_time_units_preserve_microseconds_without_floating_point_rounding() {
        for (unit, expected) in [
            (ReplayTimeUnit::Clock, "00:01.234"),
            (ReplayTimeUnit::Seconds, "1.234567 s"),
            (ReplayTimeUnit::Milliseconds, "1234.567 ms"),
            (ReplayTimeUnit::Microseconds, "1234567 µs"),
        ] {
            assert_eq!(unit.format(1_234_567), expected);
        }
        assert_eq!(ReplayTimeUnit::Seconds.format(0), "0.000000 s");
        assert_eq!(ReplayTimeUnit::Milliseconds.format(999), "0.999 ms");
        assert_eq!(
            ReplayTimeUnit::Microseconds.format(SENSOR_TIME_END_EXCLUSIVE_MAX),
            "18446744073709551616 µs"
        );
        assert_eq!(
            ReplayTimeUnit::Seconds.format(SENSOR_TIME_END_EXCLUSIVE_MAX),
            "18446744073709.551616 s"
        );
    }

    #[gpui::test]
    async fn mounted_time_unit_choices_work_with_pointer_and_keyboard_without_seeking(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            cx.notify();
        });
        window_cx.simulate_resize(gpui::size(px(640.), px(480.)));
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let track = window_cx.debug_bounds("replay-timeline-track").unwrap();
        for unit in ReplayTimeUnit::ALL {
            let bounds = window_cx.debug_bounds(unit.element_id()).unwrap();
            assert!(bounds.bottom() <= px(480.));
            window_cx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::default());
            window_cx.simulate_mouse_down(
                bounds.center(),
                MouseButton::Left,
                gpui::Modifiers::default(),
            );
            window_cx.simulate_mouse_up(
                bounds.center(),
                MouseButton::Left,
                gpui::Modifiers::default(),
            );
            window_cx.update(|window, app| window.draw(app).clear(app));
            panel.read_with(window_cx, |panel, _| {
                assert_eq!(panel.time_unit, unit);
                assert_eq!(
                    panel
                        .controller
                        .snapshot()
                        .unwrap()
                        .timeline
                        .sensor_time_range,
                    snapshot().timeline.sensor_time_range
                );
                assert_eq!(panel.controller.snapshot().unwrap().timeline.cursor_us, 200);
                assert!(panel.controller.pending_request().is_none());
            });
            assert_eq!(window_cx.debug_bounds("replay-timeline-track"), Some(track));
        }
        let focus = panel.read_with(window_cx, |panel, _| panel.time_unit_focus[1].clone());
        window_cx.update(|window, app| focus.focus(window, app));
        press_and_release_keys(window_cx, "enter");
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(panel.time_unit, ReplayTimeUnit::Seconds)
        });
        let focus = panel.read_with(window_cx, |panel, _| panel.time_unit_focus[2].clone());
        window_cx.update(|window, app| focus.focus(window, app));
        press_and_release_keys(window_cx, "space");
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(panel.time_unit, ReplayTimeUnit::Milliseconds)
        });
    }

    #[gpui::test]
    async fn mounted_controls_stay_in_place_across_pending_playback_and_error_states(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        for width in [640., 756., 1024., 1440.] {
            window_cx.simulate_resize(gpui::size(px(width), px(768.)));
            panel.update(window_cx, |panel, cx| {
                panel.controller = controller();
                panel.message = None;
                panel.advanced_inspector_open = true;
                cx.notify();
            });
            window_cx.update(|window, app| window.draw(app).clear(app));
            window_cx.run_until_parked();
            let ids = [
                "replay-step-back",
                "replay-play-pause",
                "replay-step-forward",
                "replay-timeline-track",
                "replay-export-mode-derived",
            ];
            let baseline = ids.map(|id| window_cx.debug_bounds(id).unwrap());
            for state in 0..4 {
                panel.update(window_cx, |panel, cx| match state {
                    0 => panel.activate(PanelAction::TogglePlayback, cx),
                    1 => {
                        let request = dispatched_request(&mut panel.controller);
                        let mut playing = snapshot();
                        playing.timeline.playing = true;
                        panel.receive_result(
                            ReplayAnalysisResult {
                                generation: request.generation,
                                request_id: request.request_id,
                                outcome: ReplayAnalysisOutcome::Applied {
                                    snapshot: playing,
                                    temporal_state_reset: false,
                                },
                            },
                            cx,
                        );
                    }
                    2 => panel.activate(
                        PanelAction::SelectExportMode(ClipExportMode::FilteredDerived),
                        cx,
                    ),
                    _ => {
                        panel.message = Some(
                            "The replay request could not be applied. Try the action again."
                                .repeat(8),
                        );
                        cx.notify();
                    }
                });
                window_cx.update(|window, app| window.draw(app).clear(app));
                window_cx.run_until_parked();
                for (id, expected) in ids.into_iter().zip(baseline) {
                    assert_eq!(
                        window_cx.debug_bounds(id),
                        Some(expected),
                        "{id} moved at width {width}, state {state}"
                    );
                }
            }
        }
    }

    #[test]
    fn nonzero_recording_origin_uses_the_same_duration_for_labels_targets_and_selection() {
        let bounds = SensorTimeBounds::new(1_708_000, 66_451_259).unwrap();
        assert_eq!(bounds.span_us(), 64_743_259);
        assert_eq!(format_relative_time(bounds.span_us()), "01:04.743");
        for (fraction, sensor_time_us) in [
            (0.0, 1_708_000),
            (0.25, 17_893_815),
            (0.5, 34_079_630),
            (0.75, 50_265_444),
            (1.0, 66_451_259),
        ] {
            assert_eq!(
                bounds.sensor_time_at_fraction(fraction).unwrap(),
                sensor_time_us
            );
            assert!(
                (bounds.fraction_at(u128::from(sensor_time_us)) - f64::from(fraction)).abs()
                    <= 1.0 / bounds.span_us() as f64
            );
        }
        assert_eq!(bounds.elapsed_us(bounds.start_us), 0);
        assert_eq!(bounds.elapsed_us(bounds.end_us_inclusive), bounds.span_us());
        let selection = bounds.as_exclusive_range();
        assert_eq!(selection.start_us, 1_708_000);
        assert_eq!(selection.end_us_exclusive, 66_451_260);
        assert!(selection.contains(bounds.end_us_inclusive));
        assert_eq!(bounds.fraction_at(selection.end_us_exclusive), 1.0);
        assert!(bounds.sensor_time_at_fraction(f32::NAN).is_err());
    }

    #[test]
    fn filter_contract_validates_half_open_ranges_geometry_order_and_bounds() {
        let bounds = SensorTimeRange::new(100, 301).unwrap();
        let geometry = SensorGeometry {
            width: 1280,
            height: 720,
        };
        let mut chain = ReplayFilterChain {
            filters: vec![
                ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
                    start_us: 120,
                    end_us_exclusive: 300,
                }),
                ReplayFilterSpec::SpatialRoi(SpatialROIFilter {
                    x_min: 1,
                    y_min: 1,
                    x_max_exclusive: 1280,
                    y_max_exclusive: 720,
                }),
                ReplayFilterSpec::Polarity(PolarityFilter {
                    include_on: true,
                    include_off: false,
                }),
                ReplayFilterSpec::PerPixelRefractory(PerPixelRefractoryFilter {
                    refractory_us: 25,
                }),
                ReplayFilterSpec::SpatiotemporalNeighbor(SpatiotemporalNeighborFilter {
                    time_window_us: 30,
                    radius_px: 4,
                    min_neighbors: 80,
                }),
            ],
        };
        assert!(chain.validate(bounds, geometry).is_ok());
        assert!(chain.kind_order().len() == MAX_FILTER_COUNT);
        {
            let ReplayFilterSpec::TemporalRange(temporal) = &mut chain.filters[0] else {
                panic!("temporal filter order changed")
            };
            temporal.end_us_exclusive = 302;
        }
        assert!(chain.validate(bounds, geometry).is_err());
        {
            let ReplayFilterSpec::TemporalRange(temporal) = &mut chain.filters[0] else {
                panic!("temporal filter order changed")
            };
            temporal.end_us_exclusive = 300;
        }
        {
            let ReplayFilterSpec::SpatialRoi(roi) = &mut chain.filters[1] else {
                panic!("ROI filter order changed")
            };
            roi.x_max_exclusive = 1281;
        }
        assert!(chain.validate(bounds, geometry).is_err());
        {
            let ReplayFilterSpec::SpatialRoi(roi) = &mut chain.filters[1] else {
                panic!("ROI filter order changed")
            };
            roi.x_max_exclusive = 1280;
        }
        chain.filters.push(chain.filters[2].clone());
        assert!(chain.validate(bounds, geometry).is_err());
        assert!(
            ReplayFilterChain {
                filters: vec![ReplayFilterSpec::SpatiotemporalNeighbor(
                    SpatiotemporalNeighborFilter {
                        time_window_us: 1,
                        radius_px: MAX_NEIGHBOR_RADIUS + 1,
                        min_neighbors: 1,
                    }
                )],
            }
            .validate(bounds, geometry)
            .is_err()
        );
        assert!(
            ReplayFilterChain {
                filters: vec![ReplayFilterSpec::PerPixelRefractory(
                    PerPixelRefractoryFilter { refractory_us: 1 }
                )],
            }
            .validate(
                bounds,
                SensorGeometry {
                    width: 2049,
                    height: 1024
                }
            )
            .is_err()
        );
    }

    #[test]
    fn drag_seeks_each_latest_target_after_the_matching_preview_paint() {
        let mut controller = controller();
        controller.begin_scrub().unwrap();
        controller.update_scrub(140).unwrap();
        let first = dispatched_request(&mut controller);
        assert_eq!(
            first.operation,
            ReplayOperation::Seek {
                sensor_time_us: 140,
                reset_temporal_state: true,
            }
        );
        controller.update_scrub(188).unwrap();
        controller.update_scrub(260).unwrap();
        assert_eq!(controller.scrub_target_us(), Some(260));
        assert!(controller.take_requests().is_empty());
        assert_eq!(controller.release_scrub().unwrap(), Some(first.request_id));

        let mut first_snapshot = snapshot();
        first_snapshot.timeline.cursor_us = 140;
        first_snapshot.timeline.previous_step_target_us = Some(120);
        first_snapshot.timeline.next_step_target_us = Some(160);
        assert!(first_snapshot.validate().is_ok());
        assert!(applied(&mut controller, &first, first_snapshot));
        assert!(controller.preview_frame_painted(1, 140));
        assert!(controller.last_scrub_paint_latency().is_some());
        let second = dispatched_request(&mut controller);
        assert_eq!(
            second.operation,
            ReplayOperation::Seek {
                sensor_time_us: 260,
                reset_temporal_state: true,
            }
        );

        let mut final_snapshot = snapshot();
        final_snapshot.timeline.cursor_us = 260;
        final_snapshot.timeline.previous_step_target_us = Some(240);
        final_snapshot.timeline.next_step_target_us = Some(280);
        assert!(final_snapshot.validate().is_ok());
        assert!(applied(&mut controller, &second, final_snapshot));
        assert!(controller.preview_frame_painted(2, 260));
        assert_eq!(controller.snapshot().unwrap().timeline.cursor_us, 260);
        assert_eq!(controller.scrub_target_us(), None);
        assert!(controller.pending_request().is_none());
    }

    #[test]
    fn drag_matches_painted_frames_in_both_result_orders_without_accepting_old_frames() {
        for paint_before_result in [false, true] {
            let mut controller = controller();
            assert!(!controller.preview_frame_painted(10, 200));
            controller.begin_scrub().unwrap();
            controller.update_scrub(140).unwrap();
            let first = dispatched_request(&mut controller);
            controller.update_scrub(260).unwrap();
            assert!(!controller.preview_frame_painted(11, 200));
            if paint_before_result {
                assert!(!controller.preview_frame_painted(12, 140));
            }
            let mut first_snapshot = snapshot();
            first_snapshot.timeline.cursor_us = 140;
            first_snapshot.timeline.previous_step_target_us = Some(120);
            first_snapshot.timeline.next_step_target_us = Some(160);
            assert!(first_snapshot.validate().is_ok());
            assert!(controller.receive_result_with_preview(
                ReplayAnalysisResult {
                    generation: first.generation,
                    request_id: first.request_id,
                    outcome: ReplayAnalysisOutcome::Applied {
                        snapshot: first_snapshot,
                        temporal_state_reset: true,
                    },
                },
                Some(12),
            ));
            if !paint_before_result {
                assert!(matches!(
                    controller
                        .pending_request()
                        .map(|request| &request.operation),
                    Some(ReplayOperation::Seek {
                        sensor_time_us: 260,
                        ..
                    })
                ));
                assert!(!controller.preview_frame_painted(11, 200));
                assert!(controller.preview_frame_painted(12, 140));
            }
            assert_eq!(controller.scrub_target_us(), Some(260));
            assert!(controller.last_scrub_paint_latency().is_some());
            assert!(!controller.preview_frame_painted(12, 140));
            let next = dispatched_request(&mut controller);
            assert_eq!(
                next.operation,
                ReplayOperation::Seek {
                    sensor_time_us: 260,
                    reset_temporal_state: true,
                }
            );
            assert!(!controller.scrubbing.as_ref().unwrap().released);
        }
    }

    #[test]
    fn cancelling_a_playing_drag_restores_position_and_playback_after_paint() {
        let mut controller = controller();
        controller.connected.as_mut().unwrap().1.timeline.playing = true;
        controller.begin_scrub().unwrap();
        controller.update_scrub(260).unwrap();
        let pause = dispatched_request(&mut controller);
        assert_eq!(
            pause.operation,
            ReplayOperation::SetPlayback { playing: false }
        );
        let mut paused_snapshot = snapshot();
        paused_snapshot.timeline.playing = false;
        assert!(applied(&mut controller, &pause, paused_snapshot));

        let queued_seek = controller.pending_request().unwrap().clone();
        assert_eq!(
            queued_seek.operation,
            ReplayOperation::Seek {
                sensor_time_us: 260,
                reset_temporal_state: true,
            }
        );
        assert_eq!(
            controller.cancel_scrub().unwrap(),
            Some(queued_seek.request_id)
        );
        let seek = dispatched_request(&mut controller);
        assert_eq!(
            seek.operation,
            ReplayOperation::Seek {
                sensor_time_us: 200,
                reset_temporal_state: true,
            }
        );
        let mut restored_snapshot = snapshot();
        restored_snapshot.timeline.playing = false;
        assert!(applied(&mut controller, &seek, restored_snapshot));
        assert!(controller.preview_frame_painted(1, 200));

        let resume = dispatched_request(&mut controller);
        assert_eq!(
            resume.operation,
            ReplayOperation::SetPlayback { playing: true }
        );
        let mut resumed_snapshot = snapshot();
        resumed_snapshot.timeline.playing = true;
        assert!(applied(&mut controller, &resume, resumed_snapshot));
        assert_eq!(controller.scrub_target_us(), None);
        assert!(controller.snapshot().unwrap().timeline.playing);
    }

    #[test]
    fn invalid_scrub_range_does_not_replace_the_last_valid_drag_position() {
        let mut controller = controller();
        controller.begin_scrub().unwrap();
        controller.update_scrub(150).unwrap();
        assert!(controller.update_scrub(301).is_err());
        let request_id = controller.release_scrub().unwrap().unwrap();
        let request = dispatched_request(&mut controller);
        assert_eq!(request.request_id, request_id);
        assert_eq!(
            request.operation,
            ReplayOperation::Seek {
                sensor_time_us: 150,
                reset_temporal_state: true,
            }
        );
    }

    #[test]
    fn backward_step_is_a_temporal_state_resetting_seek_and_ack_is_authoritative() {
        let mut controller = controller();
        let request_id = controller.request_step_backward().unwrap();
        let request = dispatched_request(&mut controller);
        assert_eq!(request.request_id, request_id);
        assert_eq!(
            request.operation,
            ReplayOperation::StepBackward {
                from_sensor_time_us: 200,
                to_sensor_time_us: 180,
                reset_temporal_state: true,
            }
        );
        assert_eq!(controller.snapshot().unwrap().timeline.cursor_us, 200);
        let mut response = snapshot();
        response.timeline.cursor_us = 180;
        response.timeline.previous_step_target_us = Some(160);
        response.timeline.next_step_target_us = Some(200);
        assert!(applied(&mut controller, &request, response));
        assert_eq!(controller.snapshot().unwrap().timeline.cursor_us, 180);
    }

    #[test]
    fn playing_step_waits_for_pause_ack_and_uses_updated_cursor_and_neighbor() {
        for forward in [false, true] {
            let mut controller = controller();
            let mut playing = snapshot();
            playing.timeline.playing = true;
            controller
                .accept_timeline(ReplaySessionGeneration(3), playing)
                .unwrap();
            let pause_id = if forward {
                controller.request_step_forward().unwrap()
            } else {
                controller.request_step_backward().unwrap()
            };
            let pause = dispatched_request(&mut controller);
            assert_eq!(pause.request_id, pause_id);
            assert_eq!(
                pause.operation,
                ReplayOperation::SetPlayback { playing: false }
            );
            let mut paused = snapshot();
            paused.timeline.cursor_us = 240;
            paused.timeline.previous_step_target_us = Some(220);
            paused.timeline.next_step_target_us = Some(260);
            assert!(applied(&mut controller, &pause, paused));
            let step = dispatched_request(&mut controller);
            assert_eq!(
                step.operation,
                if forward {
                    ReplayOperation::StepForward {
                        from_sensor_time_us: 240,
                        to_sensor_time_us: 260,
                        reset_temporal_state: true,
                    }
                } else {
                    ReplayOperation::StepBackward {
                        from_sensor_time_us: 240,
                        to_sensor_time_us: 220,
                        reset_temporal_state: true,
                    }
                }
            );
            let mut stepped = snapshot();
            stepped.timeline.cursor_us = if forward { 260 } else { 220 };
            stepped.timeline.previous_step_target_us = Some(200);
            stepped.timeline.next_step_target_us = Some(280);
            assert!(applied(&mut controller, &step, stepped));
            assert!(!controller.snapshot().unwrap().timeline.playing);
            assert!(controller.pending_request().is_none());
        }
    }

    #[test]
    fn play_and_pause_are_acknowledged_timeline_requests() {
        let mut controller = controller();
        for playing in [true, false] {
            let request_id = controller.request_playback(playing).unwrap();
            let request = dispatched_request(&mut controller);
            assert_eq!(request.request_id, request_id);
            assert_eq!(request.operation, ReplayOperation::SetPlayback { playing });
            let mut response = controller.snapshot().unwrap().clone();
            response.timeline.playing = playing;
            assert!(applied(&mut controller, &request, response));
            assert_eq!(controller.snapshot().unwrap().timeline.playing, playing);
        }
    }

    #[test]
    fn playback_filter_draft_order_reset_and_bypass_are_typed_requests() {
        let mut controller = controller();
        assert!(
            controller
                .add_filter(ReplayFilterKind::TemporalRange)
                .is_ok()
        );
        assert!(controller.add_filter(ReplayFilterKind::Polarity).is_ok());
        controller.move_filter(1, true).unwrap();
        controller.toggle_polarity(0, true).unwrap();
        assert!(controller.filters_dirty());
        let apply_id = controller.request_apply_filters().unwrap();
        let apply = dispatched_request(&mut controller);
        assert_eq!(apply.request_id, apply_id);
        let ReplayOperation::SetFilters {
            filters,
            preserve_original_events,
            reset_temporal_state,
        } = &apply.operation
        else {
            panic!("filter edit was not typed as SetFilters")
        };
        assert!(*preserve_original_events);
        assert!(*reset_temporal_state);
        assert_eq!(
            filters.kind_order(),
            vec![ReplayFilterKind::Polarity, ReplayFilterKind::TemporalRange]
        );
        let mut response = snapshot();
        response.filters = filters.clone();
        assert!(applied(&mut controller, &apply, response));
        assert!(!controller.filters_dirty());
        assert!(controller.request_set_bypass(true).is_ok());
        let bypass = dispatched_request(&mut controller);
        assert_eq!(
            bypass.operation,
            ReplayOperation::SetBypass {
                bypassed: true,
                preserve_original_events: true,
                reset_temporal_state: true,
            }
        );
        let mut response = controller.snapshot().unwrap().clone();
        response.filters_bypassed = true;
        assert!(applied(&mut controller, &bypass, response));
        assert!(controller.request_reset_filters().is_ok());
        let reset = dispatched_request(&mut controller);
        assert_eq!(
            reset.operation,
            ReplayOperation::ResetFilters {
                preserve_original_events: true,
                reset_temporal_state: true,
            }
        );
        let mut response = snapshot();
        response.filters_bypassed = true;
        assert!(applied(&mut controller, &reset, response));
        assert_eq!(
            controller.snapshot().unwrap().timeline.source_path,
            PathBuf::from("/recordings/source.mcap")
        );
        assert!(controller.snapshot().unwrap().filters.filters.is_empty());
    }

    #[test]
    fn rejected_and_stale_generation_or_request_results_never_overwrite_state() {
        let mut controller = controller();
        let id = controller.request_seek(220).unwrap();
        let request = dispatched_request(&mut controller);
        let prior = controller.snapshot().unwrap().clone();
        assert!(!controller.receive_result(ReplayAnalysisResult {
            generation: ReplaySessionGeneration(2),
            request_id: id,
            outcome: ReplayAnalysisOutcome::Rejected("old source".into()),
        }));
        assert!(!controller.receive_result(ReplayAnalysisResult {
            generation: request.generation,
            request_id: ReplayRequestId(id.0 + 1),
            outcome: ReplayAnalysisOutcome::Rejected("wrong request".into()),
        }));
        assert_eq!(controller.snapshot(), Some(&prior));
        assert!(controller.receive_result(ReplayAnalysisResult {
            generation: request.generation,
            request_id: id,
            outcome: ReplayAnalysisOutcome::Rejected("seek refused".into()),
        }));
        assert_eq!(controller.snapshot(), Some(&prior));
        assert!(controller.last_message().unwrap().contains("seek refused"));
        assert!(
            !controller
                .accept_timeline(ReplaySessionGeneration(2), snapshot())
                .unwrap()
        );
    }

    #[test]
    fn generation_change_clears_pending_requests_and_rejects_old_results() {
        let mut controller = controller();
        let id = controller.request_playback(true).unwrap();
        let old = dispatched_request(&mut controller);
        assert!(
            controller
                .accept_timeline(ReplaySessionGeneration(4), snapshot())
                .unwrap()
        );
        assert!(controller.pending_request().is_none());
        assert!(!controller.receive_result(ReplayAnalysisResult {
            generation: old.generation,
            request_id: id,
            outcome: ReplayAnalysisOutcome::Rejected("stale".into()),
        }));
        assert_eq!(controller.gate(), ReplayTransportGate::Connected);
    }

    #[test]
    fn export_pending_success_and_error_keep_original_and_derived_distinct() {
        let mut controller = controller();
        controller
            .request_set_range(SensorTimeRange::new(130, 190).unwrap())
            .unwrap();
        let range_request = dispatched_request(&mut controller);
        let mut response = snapshot();
        response.timeline.in_point_us = Some(130);
        response.timeline.out_point_us_exclusive = Some(190);
        assert!(applied(&mut controller, &range_request, response));
        controller.add_filter(ReplayFilterKind::Polarity).unwrap();
        let filters_id = controller.request_apply_filters().unwrap();
        let filters_request = dispatched_request(&mut controller);
        assert_eq!(filters_request.request_id, filters_id);
        let mut filtered_snapshot = snapshot();
        filtered_snapshot.timeline.in_point_us = Some(130);
        filtered_snapshot.timeline.out_point_us_exclusive = Some(190);
        filtered_snapshot.filters = controller.draft_filters().unwrap().clone();
        assert!(applied(
            &mut controller,
            &filters_request,
            filtered_snapshot
        ));
        let original_id = controller
            .request_export_clip(ClipExportMode::OriginalEvents)
            .unwrap();
        let original = dispatched_request(&mut controller);
        assert_eq!(original.request_id, original_id);
        assert_eq!(
            controller.pending_dispatch_state(),
            Some("awaiting replay backend acknowledgement")
        );
        let ReplayOperation::ExportClip {
            range,
            mode,
            filter_specs,
            output_path,
            source_generation,
        } = &original.operation
        else {
            panic!("clip export was not represented by the typed producer request")
        };
        assert_eq!(*range, SensorTimeRange::new(130, 190).unwrap());
        assert_eq!(*mode, ClipExportMode::OriginalEvents);
        assert!(filter_specs.filters.is_empty());
        assert_eq!(
            output_path.parent(),
            Some(PathBuf::from("/exports").as_path())
        );
        assert_eq!(*source_generation, ReplaySessionGeneration(3));
        assert!(controller.receive_result(ReplayAnalysisResult {
            generation: original.generation,
            request_id: original.request_id,
            outcome: ReplayAnalysisOutcome::Exported(clip_receipt(&original, "[]")),
        }));
        assert!(
            controller
                .last_message()
                .unwrap()
                .contains("Exported Original events")
        );
        let derived_id = controller
            .request_export_clip(ClipExportMode::FilteredDerived)
            .unwrap();
        let derived = dispatched_request(&mut controller);
        assert_eq!(derived.request_id, derived_id);
        assert!(controller.receive_result(ReplayAnalysisResult {
            generation: derived.generation,
            request_id: derived.request_id,
            outcome: ReplayAnalysisOutcome::ExportFailed("writer rejected the clip".into()),
        }));
        assert!(
            controller
                .last_message()
                .unwrap()
                .contains("Filtered derived clip export failed")
        );
        let original = controller.snapshot().unwrap().timeline.source_path.clone();
        assert_eq!(original, PathBuf::from("/recordings/source.mcap"));
    }

    #[test]
    fn clip_progress_and_cancel_are_correlated_to_the_pending_export() {
        let mut controller = controller();
        let range = SensorTimeRange::new(130, 190).unwrap();
        controller.request_set_range(range).unwrap();
        let range_request = dispatched_request(&mut controller);
        let mut selected_snapshot = snapshot();
        selected_snapshot.timeline.in_point_us = Some(130);
        selected_snapshot.timeline.out_point_us_exclusive = Some(190);
        assert!(applied(&mut controller, &range_request, selected_snapshot));
        let export_id = controller
            .request_export_clip(ClipExportMode::OriginalEvents)
            .unwrap();
        let export = dispatched_request(&mut controller);
        let progress = ClipExportProgress {
            input_events: 20,
            input_triggers: 4,
            selected_events: 16,
            selected_triggers: 3,
            decoded_sensor_bytes: 1024,
            output_payload_bytes: 768,
        };
        assert!(controller.receive_progress(ReplayAnalysisProgressEvent {
            generation: export.generation,
            request_id: export_id,
            progress: progress.clone(),
        }));
        assert_eq!(controller.export_progress(), Some(&progress));
        assert!(controller.can_cancel_export());
        controller.request_cancel_export().unwrap();
        assert!(controller.export_cancel_requested());
        assert_eq!(
            controller.take_export_cancel_requests(),
            vec![ReplayExportCancelRequest {
                generation: export.generation,
                export_request_id: export_id,
            }]
        );
        assert!(!controller.receive_progress(ReplayAnalysisProgressEvent {
            generation: export.generation,
            request_id: ReplayRequestId(export_id.0 + 1),
            progress: progress.clone(),
        }));
        let regressive = ClipExportProgress {
            input_events: 19,
            ..progress
        };
        assert!(!controller.receive_progress(ReplayAnalysisProgressEvent {
            generation: export.generation,
            request_id: export_id,
            progress: regressive,
        }));
        assert!(controller.receive_result(ReplayAnalysisResult {
            generation: export.generation,
            request_id: export_id,
            outcome: ReplayAnalysisOutcome::ExportCancelled("cancel acknowledged".into()),
        }));
        assert!(controller.pending_request().is_none());
        assert!(!controller.export_cancel_requested());
        assert!(
            controller
                .last_message()
                .unwrap()
                .contains("cancelled by the worker")
        );
    }

    #[test]
    fn export_rejects_invalid_ranges_and_receipts_that_target_the_source() {
        let mut controller = controller();
        assert_eq!(
            controller.request_export_clip(ClipExportMode::OriginalEvents),
            Err(ReplayControllerError::NoSelection)
        );
        controller
            .request_set_range(SensorTimeRange::new(130, 190).unwrap())
            .unwrap();
        let range_request = dispatched_request(&mut controller);
        let mut response = snapshot();
        response.timeline.in_point_us = Some(130);
        response.timeline.out_point_us_exclusive = Some(190);
        assert!(applied(&mut controller, &range_request, response));
        controller
            .request_export_clip(ClipExportMode::OriginalEvents)
            .unwrap();
        let request = dispatched_request(&mut controller);
        let mut receipt = clip_receipt(&request, "[]");
        receipt.output_path = request.input_path.clone();
        assert!(controller.receive_result(ReplayAnalysisResult {
            generation: request.generation,
            request_id: request.request_id,
            outcome: ReplayAnalysisOutcome::Exported(receipt),
        }));
        assert!(
            controller
                .last_message()
                .unwrap()
                .contains("clip receipt that does not match")
        );
    }

    #[test]
    fn live_source_session_and_recording_context_lock_every_request() {
        let mut controller = controller();
        controller.set_host_context(ReplayHostContext {
            source: Source::Camera,
            live_session_active: true,
            live_recording_active: true,
            replay_session_active: false,
            source_generation: None,
            replay_analysis_error: None,
            export_directory: PathBuf::from("/exports"),
            recording_active: false,
        });
        assert_eq!(controller.gate(), ReplayTransportGate::ReplayOnly);
        assert_eq!(
            controller.request_seek(180),
            Err(ReplayControllerError::ReplayOnly)
        );
        assert!(controller.snapshot().is_none());
        controller.set_host_context(ReplayHostContext {
            source: Source::Replay,
            live_session_active: true,
            live_recording_active: false,
            replay_session_active: true,
            source_generation: Some(1),
            replay_analysis_error: None,
            export_directory: PathBuf::from("/exports"),
            recording_active: false,
        });
        assert_eq!(controller.gate(), ReplayTransportGate::LiveSession);
        assert_eq!(
            controller.request_playback(true),
            Err(ReplayControllerError::LiveSessionLocked)
        );
        controller.set_host_context(ReplayHostContext {
            source: Source::Replay,
            live_session_active: false,
            live_recording_active: true,
            replay_session_active: true,
            source_generation: Some(1),
            replay_analysis_error: None,
            export_directory: PathBuf::from("/exports"),
            recording_active: false,
        });
        assert_eq!(controller.gate(), ReplayTransportGate::LiveRecording);
        assert_eq!(
            controller.request_step_backward(),
            Err(ReplayControllerError::LiveRecordingLocked)
        );
    }

    #[test]
    fn replay_session_source_generation_tears_down_stale_connection_and_results() {
        let mut controller = controller();
        let request_id = controller.request_playback(true).unwrap();
        let stale_request = dispatched_request(&mut controller);
        controller.set_host_context(ReplayHostContext {
            source: Source::Replay,
            live_session_active: false,
            live_recording_active: false,
            replay_session_active: true,
            source_generation: Some(2),
            replay_analysis_error: None,
            export_directory: PathBuf::from("/exports"),
            recording_active: false,
        });
        assert_eq!(controller.gate(), ReplayTransportGate::Connecting);
        assert!(controller.snapshot().is_none());
        assert!(controller.pending_request().is_none());
        assert!(!controller.receive_result(ReplayAnalysisResult {
            generation: stale_request.generation,
            request_id,
            outcome: ReplayAnalysisOutcome::Rejected("old source response".into()),
        }));
        assert!(
            !controller
                .accept_timeline_for_source(1, ReplaySessionGeneration(4), snapshot())
                .unwrap()
        );
        assert!(
            controller
                .accept_timeline_for_source(2, ReplaySessionGeneration(4), snapshot())
                .unwrap()
        );
        assert_eq!(controller.gate(), ReplayTransportGate::Connected);
        controller.set_host_context(ReplayHostContext {
            source: Source::Replay,
            live_session_active: false,
            live_recording_active: false,
            replay_session_active: false,
            source_generation: Some(2),
            replay_analysis_error: None,
            export_directory: PathBuf::from("/exports"),
            recording_active: false,
        });
        assert_eq!(controller.gate(), ReplayTransportGate::Inactive);
        assert!(controller.snapshot().is_none());
        assert!(controller.last_message().is_none());
    }

    #[test]
    fn rejection_counts_reconcile_per_filter_in_order_and_total() {
        let mut snapshot = snapshot();
        snapshot.filters = ReplayFilterChain {
            filters: vec![ReplayFilterSpec::Polarity(PolarityFilter {
                include_on: true,
                include_off: false,
            })],
        };
        snapshot.filter_counts = Some(ReplayFilterCounts {
            input_count: 10,
            retained_count: 6,
            rejected_count: 4,
            stages: vec![ReplayFilterStageCounts {
                filter: ReplayFilterKind::Polarity,
                input_count: 10,
                retained_count: 6,
                rejected_count: 4,
            }],
        });
        assert!(snapshot.validate().is_ok());
        snapshot.filter_counts.as_mut().unwrap().stages[0].rejected_count = 3;
        assert!(snapshot.validate().is_err());
    }

    #[test]
    fn timeline_geometry_clamps_window_coordinates_and_rejects_unlaid_out_tracks() {
        let geometry = TimelineTrackGeometry {
            left: 412.0,
            width: 250.0,
        };
        assert_eq!(geometry.fraction(412.0).unwrap(), 0.0);
        assert_eq!(geometry.fraction(537.0).unwrap(), 0.5);
        assert_eq!(geometry.fraction(662.0).unwrap(), 1.0);
        assert_eq!(geometry.fraction(-200.0).unwrap(), 0.0);
        assert_eq!(geometry.fraction(2000.0).unwrap(), 1.0);
        assert!(TimelineTrackGeometry::default().fraction(10.0).is_err());
        assert!(geometry.fraction(f32::NAN).is_err());
    }

    #[gpui::test]
    async fn laid_out_track_scrubs_using_its_actual_canvas_bounds(cx: &mut TestAppContext) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        panel.update(window_cx, |panel, cx| {
            let geometry = panel.track_geometry.get();
            assert!(geometry.width > 0.0);
            panel.controller.begin_scrub().unwrap();
            panel
                .scrub_at_x(geometry.left + geometry.width / 4.0, cx)
                .unwrap();
            assert_eq!(panel.controller.scrub_target_us(), Some(150));
            assert_eq!(
                panel.controller.pending_request().unwrap().operation,
                ReplayOperation::Seek {
                    sensor_time_us: 150,
                    reset_temporal_state: true,
                }
            );
            panel.controller.release_scrub().unwrap();
            let requests = panel.take_requests();
            assert_eq!(requests.len(), 1);
            assert_eq!(
                requests[0].operation,
                ReplayOperation::Seek {
                    sensor_time_us: 150,
                    reset_temporal_state: true,
                }
            );
        });
    }

    #[gpui::test]
    async fn mounted_nonzero_duration_track_emits_exact_seek_targets_after_resize(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        let mut recording = snapshot();
        recording.timeline.sensor_time_range =
            SensorTimeBounds::new(1_708_000, 66_451_259).unwrap();
        recording.timeline.cursor_us = 1_708_000;
        recording.timeline.previous_step_target_us = None;
        recording.timeline.next_step_target_us = Some(34_079_630);
        recording.validate().unwrap();

        for (width, height) in [(640.0, 480.0), (1024.0, 768.0), (1440.0, 900.0)] {
            window_cx.simulate_resize(gpui::size(px(width), px(height)));
            for (fraction, expected) in [
                (0.0, 1_708_000),
                (0.25, 17_893_815),
                (0.5, 34_079_630),
                (0.75, 50_265_444),
                (1.0, 66_451_259),
            ] {
                panel.update(window_cx, |panel, cx| {
                    panel.controller = controller();
                    panel
                        .controller
                        .accept_timeline(ReplaySessionGeneration(4), recording.clone())
                        .unwrap();
                    cx.notify();
                });
                window_cx.update(|window, app| window.draw(app).clear(app));
                window_cx.run_until_parked();
                let track = window_cx.debug_bounds("replay-timeline-track").unwrap();
                let target = gpui::point(
                    track.origin.x + track.size.width * fraction,
                    track.center().y,
                );
                window_cx.simulate_mouse_move(track.center(), None, gpui::Modifiers::default());
                window_cx.simulate_mouse_down(
                    track.center(),
                    MouseButton::Left,
                    gpui::Modifiers::default(),
                );
                window_cx.simulate_mouse_move(
                    target,
                    MouseButton::Left,
                    gpui::Modifiers::default(),
                );
                window_cx.simulate_mouse_up(target, MouseButton::Left, gpui::Modifiers::default());
                panel.read_with(window_cx, |panel, _| {
                    assert_eq!(panel.controller.scrub_target_us(), Some(expected));
                    assert_eq!(
                        panel.controller.pending_request().unwrap().operation,
                        ReplayOperation::Seek {
                            sensor_time_us: expected,
                            reset_temporal_state: true,
                        },
                    );
                    let geometry = panel.track_geometry.get();
                    assert_eq!(geometry.left, f32::from(track.origin.x));
                    assert_eq!(geometry.width, f32::from(track.size.width));
                });
            }
        }
    }

    #[gpui::test]
    async fn mounted_timeline_keyboard_seeks_end_and_escape_restores_drag_start(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|window, cx| {
            let panel = ReplayAnalysisPanel::new(cx);
            panel.focus_handle.focus(window, cx);
            panel
        });
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let focus_handle = panel.read_with(window_cx, |panel, _| panel.focus_handle.clone());
        window_cx.update(|window, app| focus_handle.focus(window, app));
        press_and_release_keys(window_cx, "end");
        let request = panel.update(window_cx, |panel, _| panel.take_requests().pop().unwrap());
        assert_eq!(
            request.operation,
            ReplayOperation::Seek {
                sensor_time_us: 300,
                reset_temporal_state: true,
            }
        );

        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            panel.controller.begin_scrub().unwrap();
            panel.controller.update_scrub(150).unwrap();
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.update(|window, app| focus_handle.focus(window, app));
        press_and_release_keys(window_cx, "escape");
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(panel.controller.scrub_target_us(), Some(200));
            assert_eq!(
                panel.controller.pending_request().unwrap().operation,
                ReplayOperation::Seek {
                    sensor_time_us: 200,
                    reset_temporal_state: true,
                }
            );
        });
    }

    #[gpui::test]
    async fn panel_dispatch_failure_releases_pending_request(cx: &mut TestAppContext) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            panel.controller.request_seek(250).unwrap();
            panel.dispatch_requests(&crate::process_supervisor::Supervisor::new(), cx);
            assert!(panel.controller.pending_request().is_none());
            assert!(
                panel
                    .controller
                    .last_message()
                    .unwrap()
                    .contains("not delivered")
            );
            assert!(panel.take_requests().is_empty());
        });
    }

    #[gpui::test]
    async fn constructed_native_panel_uses_replay_only_gate_outside_replay_session(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let view_state = panel.read_with(window_cx, |panel, _| {
            (
                panel.controller.gate(),
                panel.controller.can_interact(),
                panel.gate_text(),
            )
        });
        assert_eq!(view_state.0, ReplayTransportGate::ReplayOnly);
        assert!(!view_state.1);
        assert!(view_state.2.contains("Replay-only controls are locked"));
    }

    #[gpui::test]
    async fn native_tools_disclosure_preserves_the_minimum_window_timeline(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.simulate_resize(gpui::size(px(640.), px(480.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let track = window_cx.debug_bounds("replay-timeline-track").unwrap();
        assert_eq!(track.size.height, px(36.));
        assert!(
            window_cx
                .debug_bounds("replay-native-event-tools")
                .is_none()
        );
        for expanded in [true, false] {
            let disclosure = window_cx
                .debug_bounds("replay-advanced-inspector-toggle")
                .unwrap();
            window_cx.simulate_mouse_move(disclosure.center(), None, gpui::Modifiers::default());
            window_cx.simulate_mouse_down(
                disclosure.center(),
                MouseButton::Left,
                gpui::Modifiers::default(),
            );
            window_cx.simulate_mouse_up(
                disclosure.center(),
                MouseButton::Left,
                gpui::Modifiers::default(),
            );
            window_cx.update(|window, app| window.draw(app).clear(app));
            window_cx.run_until_parked();
            assert_eq!(
                panel.read_with(window_cx, |panel, _| panel.advanced_inspector_open),
                expanded
            );
            assert_eq!(
                window_cx
                    .debug_bounds("replay-native-event-tools")
                    .is_some(),
                expanded
            );
            assert_eq!(window_cx.debug_bounds("replay-timeline-track"), Some(track));
            if expanded {
                let inspector = window_cx.debug_bounds("replay-advanced-inspector").unwrap();
                assert!(inspector.size.height <= px(240.));
                for control in ["replay-native-analysis", "replay-native-export"] {
                    let bounds = window_cx.debug_bounds(control).unwrap();
                    assert!(bounds.origin.y >= inspector.origin.y);
                    assert!(bounds.bottom() <= inspector.bottom());
                }
            }
        }
    }

    #[gpui::test]
    async fn native_event_controls_open_the_source_without_starting_capture_replay(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        assert!(!panel.read_with(window_cx, |panel, _| panel.native_job_enabled()));
        let mut host = ReplayHostContext {
            source: Source::Replay,
            replay_session_active: true,
            source_generation: Some(1),
            export_directory: PathBuf::from("/exports"),
            ..Default::default()
        };
        panel.update(window_cx, |panel, cx| {
            panel.set_host_context(host.clone(), cx);
            panel.set_native_source_path(Some(PathBuf::from("/recordings/test.mcap")), cx);
        });
        assert!(panel.read_with(window_cx, |panel, _| panel.native_job_enabled()));
        host.recording_active = true;
        panel.update(window_cx, |panel, cx| {
            panel.set_host_context(host.clone(), cx);
            assert!(!panel.native_job_enabled());
            panel.activate(PanelAction::AnalyzeNativeReplay, cx);
            assert_eq!(
                panel.native_event_job.snapshot().status,
                native_event_job::NativeEventJobStatus::Idle
            );
            assert_eq!(
                panel.message.as_deref(),
                Some("Stop recording before opening Rerun or exporting event arrays.")
            );
            panel.activate(PanelAction::ExportNativeReplay, cx);
            assert_eq!(
                panel.native_event_job.snapshot().status,
                native_event_job::NativeEventJobStatus::Idle
            );
        });
        host.recording_active = false;
        host.replay_session_active = false;
        panel.update(window_cx, |panel, cx| panel.set_host_context(host, cx));
        assert!(panel.read_with(window_cx, |panel, _| panel.native_job_enabled()));
        assert!(!panel.read_with(window_cx, |panel, _| panel.rerun_link.enabled()));

        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
    }

    #[test]
    fn rerun_details_disclose_exact_rows_sampling_window_and_display_capacities() {
        let selected = rerun_details_text(
            Some(native_event_job::NativeEventJobKind::InspectInterval {
                start_us: 1_000_000,
                end_us_exclusive: 2_000_000,
            }),
            "/recordings/fixture.mcap",
        );
        assert!(selected.contains("[1000000, 2000000) µs"), "{selected}");
        assert!(selected.contains("stride 1"), "{selected}");
        assert!(
            selected.contains(&format!(
                "capacity {MAX_DISPLAYED_EVENTS_PER_POLARITY} per polarity"
            )),
            "{selected}"
        );
        assert!(
            selected.contains(&format!("{MAX_DISPLAYED_TRIGGER_EDGES} trigger edges")),
            "{selected}"
        );
        assert!(
            selected.contains("selecting logged event rows, not summed snapshots"),
            "{selected}"
        );
        let overview = rerun_details_text(None, "/recordings/fixture.mcap");
        assert!(
            overview.contains(&format!(
                "Every {OVERVIEW_STRIDE}th event per polarity across the whole recording"
            )),
            "{overview}"
        );
        assert!(
            overview.contains("All decoded events in each 50 ms window"),
            "{overview}"
        );
        assert!(
            overview.contains("selecting logged event rows, not summed snapshots"),
            "{overview}"
        );
    }

    #[gpui::test]
    async fn rerun_details_are_disclosed_without_repeating_success_or_hiding_errors(
        cx: &mut TestAppContext,
    ) {
        use native_event_job::{NativeEventJobKind, NativeEventJobStatus};

        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.simulate_resize(gpui::size(px(640.), px(480.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            panel.advanced_inspector_open = true;
            panel.native_source_path = Some(PathBuf::from("/recordings/fixture.mcap"));
            panel.native_event_job_snapshot.kind = Some(NativeEventJobKind::AnalyzeRerun);
            panel.native_event_job_snapshot.status = NativeEventJobStatus::Completed {
                summary: "Rerun opened independently. Its importer owns loading.".into(),
            };
            assert_eq!(panel.rerun_status_label(), "Opened · Independent");
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        assert!(
            window_cx
                .debug_bounds("replay-rerun-clock-status")
                .is_some()
        );
        assert!(window_cx.debug_bounds("replay-rerun-details").is_none());
        assert!(window_cx.debug_bounds("replay-native-job-status").is_none());
        assert!(
            window_cx
                .debug_bounds("replay-native-job-destination")
                .is_none()
        );
        assert!(
            window_cx
                .debug_bounds("replay-native-array-export")
                .is_some()
        );

        for expanded in [true, false] {
            let button = window_cx
                .debug_bounds("replay-rerun-details-toggle")
                .unwrap();
            window_cx.simulate_mouse_move(button.center(), None, gpui::Modifiers::default());
            window_cx.simulate_mouse_down(
                button.center(),
                MouseButton::Left,
                gpui::Modifiers::default(),
            );
            window_cx.simulate_mouse_up(
                button.center(),
                MouseButton::Left,
                gpui::Modifiers::default(),
            );
            window_cx.update(|window, app| window.draw(app).clear(app));
            window_cx.run_until_parked();
            assert_eq!(
                panel.read_with(window_cx, |panel, _| panel.rerun_details_open),
                expanded
            );
            assert_eq!(
                window_cx.debug_bounds("replay-rerun-details").is_some(),
                expanded
            );
        }

        panel.update(window_cx, |panel, cx| {
            panel.native_event_job_snapshot.status = NativeEventJobStatus::Failed {
                message: "Cannot read the selected recording. Choose an existing MCAP.".into(),
            };
            assert_eq!(panel.rerun_status_label(), "Could not open");
            assert!(!panel.rerun_details_open);
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        assert!(window_cx.debug_bounds("replay-native-job-status").is_some());
        assert!(window_cx.debug_bounds("replay-rerun-details").is_none());
    }

    #[gpui::test]
    async fn constructed_native_panel_renders_inactive_and_failed_replay_states(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let idle_camera = panel.read_with(window_cx, |panel, _| {
            (
                panel.controller.gate(),
                panel.controller.can_interact(),
                panel.gate_text(),
            )
        });
        assert_eq!(idle_camera.0, ReplayTransportGate::ReplayOnly);
        assert!(!idle_camera.1);
        assert!(!idle_camera.2.contains("not connected"));

        panel.update(window_cx, |panel, cx| {
            panel.set_host_context(
                ReplayHostContext {
                    source: Source::Replay,
                    live_session_active: false,
                    live_recording_active: false,
                    replay_session_active: true,
                    source_generation: None,
                    replay_analysis_error: None,
                    export_directory: PathBuf::from("/exports"),
                    recording_active: false,
                },
                cx,
            );
        });
        let connecting = panel.read_with(window_cx, |panel, _| {
            (
                panel.controller.gate(),
                panel.controller.can_interact(),
                panel.gate_text(),
            )
        });
        assert_eq!(connecting.0, ReplayTransportGate::Connecting);
        assert!(!connecting.1);
        assert!(connecting.2.contains("validated timeline is ready"));

        panel.update(window_cx, |panel, cx| {
            panel.set_host_context(
                ReplayHostContext {
                    source: Source::Replay,
                    live_session_active: false,
                    live_recording_active: false,
                    replay_session_active: false,
                    source_generation: Some(1),
                    replay_analysis_error: None,
                    export_directory: PathBuf::from("/exports"),
                    recording_active: false,
                },
                cx,
            );
        });
        let inactive = panel.read_with(window_cx, |panel, _| {
            (
                panel.controller.gate(),
                panel.controller.can_interact(),
                panel.gate_text(),
            )
        });
        assert_eq!(inactive.0, ReplayTransportGate::Inactive);
        assert!(!inactive.1);
        assert!(
            inactive
                .2
                .contains("inactive until an MCAP replay is opened")
        );
        assert!(!inactive.2.contains("not connected"));

        panel.update(window_cx, |panel, cx| {
            panel.set_host_context(
                ReplayHostContext {
                    source: Source::Replay,
                    live_session_active: false,
                    live_recording_active: false,
                    replay_session_active: false,
                    source_generation: Some(1),
                    replay_analysis_error: Some("invalid MCAP header".into()),
                    export_directory: PathBuf::from("/exports"),
                    recording_active: false,
                },
                cx,
            );
        });
        let failed = panel.read_with(window_cx, |panel, _| {
            (
                panel.controller.gate(),
                panel.controller.can_interact(),
                panel.gate_text(),
            )
        });
        assert_eq!(failed.0, ReplayTransportGate::Failed);
        assert!(!failed.1);
        assert!(failed.2.contains("invalid MCAP header"));
        assert!(failed.2.contains("reopen the replay"));
    }

    #[gpui::test]
    async fn focused_timeline_keyboard_activation_queues_the_sensor_time_step(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let focused = window_cx.update(|window, app| {
            panel.update(app, |panel, cx| {
                panel.set_host_context(
                    ReplayHostContext {
                        source: Source::Replay,
                        live_session_active: false,
                        live_recording_active: false,
                        replay_session_active: true,
                        source_generation: Some(1),
                        replay_analysis_error: None,
                        export_directory: PathBuf::from("/exports"),
                        recording_active: false,
                    },
                    cx,
                );
                panel
                    .accept_timeline(ReplaySessionGeneration(3), snapshot(), cx)
                    .unwrap();
                panel.focus_handle.focus(window, cx);
                panel.focus_handle.is_focused(window)
            })
        });
        assert!(focused);
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.simulate_keystrokes("right");
        let pending = panel.read_with(window_cx, |panel, _| {
            panel.controller.pending_request().cloned()
        });
        assert_eq!(
            pending.map(|request| request.operation),
            Some(ReplayOperation::StepForward {
                from_sensor_time_us: 200,
                to_sensor_time_us: 220,
                reset_temporal_state: true,
            })
        );
    }
}
