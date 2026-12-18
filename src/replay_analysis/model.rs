use super::clip::{ClipExportMode, ClipExportProgress, ClipExportReceipt};
use super::filter::{ReplayFilterChain, ReplayFilterCounts};
use super::timeline::{SensorTimeBounds, SensorTimeRange};
use crate::capture_protocol::Source;
use std::{path::PathBuf, time::Duration};

use event_filters::PlaybackSelectionError;

#[cfg(test)]
pub const SENSOR_TIME_END_EXCLUSIVE_MAX: u128 = event_filters::SENSOR_TIME_END_EXCLUSIVE_MAX;
#[cfg(test)]
pub const MAX_STATE_SENSOR_PIXELS: u64 = event_filters::MAX_STATE_SENSOR_PIXELS;
pub const MAX_FILTER_STATE_BYTES: u64 = event_filters::MAX_FILTER_STATE_BYTES;
pub const MAX_NEIGHBOR_RADIUS: u8 = event_filters::MAX_NEIGHBOR_RADIUS;
pub const MAX_FILTER_COUNT: usize = event_filters::MAX_FILTER_COUNT;
pub const DEFAULT_PLAYBACK_RATE: f64 = event_filters::DEFAULT_PLAYBACK_RATE;
#[cfg(test)]
pub const MAX_PLAYBACK_RATE: f64 = event_filters::MAX_PLAYBACK_RATE;
pub use event_filters::validate_playback_rate;
pub use native_stream_types::SensorGeometry;

pub const MAX_ACTIVITY_BINS: usize = 256;

pub(crate) const SEEK_STEP_US: i64 = 5_000_000;
pub(crate) const SEEK_LONG_US: i64 = 10_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlaybackIntent {
    Play,
    Pause,
    PlayAgain,
}

impl PlaybackIntent {
    pub(super) fn for_state(playing: bool, cursor_us: u64, end_us_inclusive: u64) -> Self {
        if cursor_us >= end_us_inclusive {
            Self::PlayAgain
        } else if playing {
            Self::Pause
        } else {
            Self::Play
        }
    }

    pub(super) fn for_playback(
        playing: bool,
        playback_loop: bool,
        cursor_us: u64,
        end_us_inclusive: u64,
    ) -> Self {
        if playing && playback_loop {
            Self::Pause
        } else {
            Self::for_state(playing, cursor_us, end_us_inclusive)
        }
    }

    pub(super) fn text(self) -> &'static str {
        match self {
            Self::Play => "▶ Play",
            Self::Pause => "⏸ Pause",
            Self::PlayAgain => "↻ Play Again",
        }
    }

    pub(super) fn requests_playback(self) -> bool {
        !matches!(self, Self::Pause)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayRate {
    Tenth,
    Quarter,
    Half,
    Normal,
    Double,
}

impl ReplayRate {
    pub const ALL: [Self; 5] = [
        Self::Tenth,
        Self::Quarter,
        Self::Half,
        Self::Normal,
        Self::Double,
    ];

    pub fn value(self) -> f64 {
        match self {
            Self::Tenth => 0.1,
            Self::Quarter => 0.25,
            Self::Half => 0.5,
            Self::Normal => 1.0,
            Self::Double => 2.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Tenth => "0.1x",
            Self::Quarter => "0.25x",
            Self::Half => "0.5x",
            Self::Normal => "1x",
            Self::Double => "2x",
        }
    }

    pub fn accessible_label(self) -> &'static str {
        match self {
            Self::Tenth => "Playback speed, one tenth",
            Self::Quarter => "Playback speed, one quarter",
            Self::Half => "Playback speed, half speed",
            Self::Normal => "Playback speed, normal",
            Self::Double => "Playback speed, double speed",
        }
    }

    pub(super) fn element_id(self) -> &'static str {
        match self {
            Self::Tenth => "replay-speed-0-1",
            Self::Quarter => "replay-speed-0-25",
            Self::Half => "replay-speed-0-5",
            Self::Normal => "replay-speed-1",
            Self::Double => "replay-speed-2",
        }
    }

    pub fn step(rate: f64, forward: bool) -> Option<Self> {
        let index = Self::ALL
            .iter()
            .position(|candidate| (candidate.value() - rate).abs() <= f64::EPSILON)?;
        if forward {
            Self::ALL.get(index + 1).copied()
        } else {
            index
                .checked_sub(1)
                .and_then(|index| Self::ALL.get(index).copied())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReplaySessionGeneration(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReplayRequestId(pub u64);

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayTimelineDescriptor {
    pub source_path: PathBuf,
    pub sensor_time_range: SensorTimeBounds,
    pub cursor_us: u64,
    pub playing: bool,
    pub playback_loop: bool,
    pub playback: super::timeline::PlaybackSelection,
    pub previous_step_target_us: Option<u64>,
    pub next_step_target_us: Option<u64>,
    pub geometry: SensorGeometry,
    pub rate: f64,
    pub activity_on: Vec<u32>,
    pub activity_off: Vec<u32>,
}

impl ReplayTimelineDescriptor {
    pub fn in_point_us(&self) -> Option<u64> {
        self.playback.in_point_us()
    }

    pub fn out_point_us_exclusive(&self) -> Option<u128> {
        self.playback.out_point_us_exclusive()
    }

    pub fn loop_bounds(&self) -> Option<(u64, u64)> {
        if !self.playback_loop {
            return None;
        }
        let start_us = self
            .in_point_us()
            .unwrap_or(self.sensor_time_range.start_us)
            .clamp(
                self.sensor_time_range.start_us,
                self.sensor_time_range.end_us_inclusive,
            );
        let end_us = self
            .out_point_us_exclusive()
            .map(|end| end.saturating_sub(1).min(u128::from(u64::MAX)) as u64)
            .unwrap_or(self.sensor_time_range.end_us_inclusive)
            .clamp(start_us, self.sensor_time_range.end_us_inclusive);
        Some((start_us, end_us))
    }

    pub fn selection(&self) -> Result<Option<SensorTimeRange>, ReplayControllerError> {
        let Some(range) = self.playback.committed() else {
            return Ok(None);
        };
        if !self.sensor_time_range.includes(range) {
            return Err(ReplayControllerError::InvalidRange(
                ReplayRangeError::RangeInsideReplay,
            ));
        }
        Ok(Some(range))
    }

    pub fn validate(&self) -> Result<(), ReplayControllerError> {
        SensorTimeBounds::new(
            self.sensor_time_range.start_us,
            self.sensor_time_range.end_us_inclusive,
        )?;
        validate_playback_rate(self.rate).map_err(|source| {
            ReplayControllerError::InvalidParameters(ReplayParameterError::PlaybackRate { source })
        })?;
        if self.activity_on.len() != self.activity_off.len()
            || self.activity_on.len() > MAX_ACTIVITY_BINS
            || self.source_path.as_os_str().is_empty()
            || !self.sensor_time_range.contains(self.cursor_us)
            || self.previous_step_target_us.is_some_and(|time| {
                !self.sensor_time_range.contains(time) || time >= self.cursor_us
            })
            || self.next_step_target_us.is_some_and(|time| {
                !self.sensor_time_range.contains(time) || time <= self.cursor_us
            })
        {
            return Err(ReplayControllerError::InvalidSnapshot(
                ReplaySnapshotError::TimelineUnavailable,
            ));
        }
        self.playback.validate(self.sensor_time_range)?;
        self.selection()?;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayAnalysisSnapshot {
    pub timeline: ReplayTimelineDescriptor,
    pub filters: ReplayFilterChain,
    pub filters_bypassed: bool,
    pub filter_counts: Option<ReplayFilterCounts>,
}

#[derive(Clone, Debug, PartialEq)]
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

#[derive(Clone, Debug, PartialEq)]
pub enum ReplayOperation {
    SetPlayback {
        playing: bool,
    },
    SetRate {
        rate: f64,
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
    SelectRange {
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
    RelocateSource {
        path: PathBuf,
    },
    SetPlaybackLoop {
        enabled: bool,
    },
}

impl ReplayOperation {
    pub(super) fn matches(&self, snapshot: &ReplayAnalysisSnapshot) -> bool {
        match self {
            Self::SetPlayback { playing } => snapshot.timeline.playing == *playing,
            Self::SetRate { rate } => snapshot.timeline.rate == *rate,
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
                snapshot.timeline.in_point_us() == Some(*sensor_time_us)
            }
            Self::SetOutPoint { end_us_exclusive } => {
                snapshot.timeline.out_point_us_exclusive() == Some(*end_us_exclusive)
            }
            Self::SetRange { range } | Self::SelectRange { range } => {
                snapshot.timeline.in_point_us() == Some(range.start_us)
                    && snapshot.timeline.out_point_us_exclusive() == Some(range.end_us_exclusive)
            }
            Self::SetPlaybackLoop { enabled } => snapshot.timeline.playback_loop == *enabled,
            Self::SetFilters { filters, .. } => snapshot.filters == *filters,
            Self::SetBypass { bypassed, .. } => snapshot.filters_bypassed == *bypassed,
            Self::ResetFilters { .. } => snapshot.filters == ReplayFilterChain::empty(),
            Self::ExportClip { .. } => false,
            Self::RelocateSource { path } => snapshot.timeline.source_path == *path,
        }
    }

    pub(super) fn requires_temporal_reset(&self) -> bool {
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
            Self::SelectRange { .. } => true,
            _ => false,
        }
    }

    pub(super) fn is_export(&self) -> bool {
        matches!(self, Self::ExportClip { .. })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayAnalysisRequest {
    pub generation: ReplaySessionGeneration,
    pub request_id: ReplayRequestId,
    pub input_path: PathBuf,
    pub operation: ReplayOperation,
}

#[derive(Clone, Debug, PartialEq)]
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

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayAnalysisResult {
    pub generation: ReplaySessionGeneration,
    pub request_id: ReplayRequestId,
    pub outcome: ReplayAnalysisOutcome,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReplayRangeError {
    PlaybackSelection { source: PlaybackSelectionError },
    RangeInsideReplay,
    PlayPositionOutsideRecording,
    PositionInsideRecording,
    InPointBeforeOutPoint,
    OutPointAfterInPointAndStart,
    RangeInsideRecording,
    NoLaterEvent,
    NoEarlierEvent,
}

impl std::fmt::Display for ReplayRangeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PlaybackSelection { source } => match source {
                PlaybackSelectionError::EmptyRange { .. }
                | PlaybackSelectionError::EndExceedsSensorBoundary { .. } => formatter
                    .write_str("Enter a valid time range. The start must come before the end."),
                PlaybackSelectionError::UnorderedBounds { .. } => {
                    formatter.write_str("Inclusive replay time bounds must be ordered.")
                }
                PlaybackSelectionError::SelectionOutsideBounds => {
                    formatter.write_str("The playback selection is outside the recording.")
                }
                PlaybackSelectionError::NonFiniteFraction => {
                    formatter.write_str("The replay timeline position must be finite.")
                }
            },
            Self::RangeInsideReplay => formatter.write_str("Choose a range inside the replay."),
            Self::PlayPositionOutsideRecording => {
                formatter.write_str("The play position is outside the recording.")
            }
            Self::PositionInsideRecording => {
                formatter.write_str("Choose a position inside the recording.")
            }
            Self::InPointBeforeOutPoint => {
                formatter.write_str("The in point must come before the out point.")
            }
            Self::OutPointAfterInPointAndStart => formatter.write_str(
                "The out point must come after the in point and the start of the recording.",
            ),
            Self::RangeInsideRecording => {
                formatter.write_str("Choose a range inside the recording.")
            }
            Self::NoLaterEvent => formatter.write_str("No later event to step to."),
            Self::NoEarlierEvent => formatter.write_str("No earlier event to step to."),
        }
    }
}

impl std::error::Error for ReplayRangeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::PlaybackSelection { source } => Some(source),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReplayParameterError {
    PlaybackRate {
        source: event_filters::PlaybackRateError,
    },
    TimelineLayoutUnavailable,
    ExportDirectoryRequired,
    FilteredExportNeedsFilter,
    FilteredExportDraftDirty,
    FilterNotInChain,
    FilterFieldValue {
        parameter_label: &'static str,
        expected: &'static str,
        source: std::num::ParseIntError,
    },
    FilterFieldMismatch,
    ScrubNotActive,
    ScrubReleased,
    FilterAlreadyInChain {
        kind_label: &'static str,
    },
    FilterAlreadyAtEnd,
    NotPolarityFilter,
    FastestPlaybackSpeed,
    SlowestPlaybackSpeed,
}

impl std::fmt::Display for ReplayParameterError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PlaybackRate { source } => write!(formatter, "{source}"),
            Self::TimelineLayoutUnavailable => {
                formatter.write_str("The replay timeline has no usable layout bounds.")
            }
            Self::ExportDirectoryRequired => {
                formatter.write_str("Choose an export folder in Settings.")
            }
            Self::FilteredExportNeedsFilter => {
                formatter.write_str("Filtered derived export needs at least one applied filter.")
            }
            Self::FilteredExportDraftDirty => formatter
                .write_str("Apply the filter draft before exporting a filtered derived clip."),
            Self::FilterNotInChain => {
                formatter.write_str("The selected filter is no longer in the chain.")
            }
            Self::FilterFieldValue {
                parameter_label,
                expected,
                ..
            } => write!(formatter, "{parameter_label} must be {expected}."),
            Self::FilterFieldMismatch => {
                formatter.write_str("The field does not belong to the selected filter.")
            }
            Self::ScrubNotActive => formatter.write_str("Drag the timeline to choose a position."),
            Self::ScrubReleased => {
                formatter.write_str("The timeline drag has already been released.")
            }
            Self::FilterAlreadyInChain { kind_label } => {
                write!(formatter, "{kind_label} is already in the filter chain.")
            }
            Self::FilterAlreadyAtEnd => {
                formatter.write_str("The filter is already at that end of the chain.")
            }
            Self::NotPolarityFilter => {
                formatter.write_str("The selected filter is not a polarity filter.")
            }
            Self::FastestPlaybackSpeed => {
                formatter.write_str("Playback speed is already at its fastest setting.")
            }
            Self::SlowestPlaybackSpeed => {
                formatter.write_str("Playback speed is already at its slowest setting.")
            }
        }
    }
}

impl std::error::Error for ReplayParameterError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::PlaybackRate { source } => Some(source),
            Self::FilterFieldValue { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplaySnapshotError {
    TimelineUnavailable,
    StopReplayBeforeOpeningAnother,
    FilterTotalsMismatch,
    FilterStageMismatch,
    FilterRejectionOverflow,
    FilterStageSumMismatch,
}

impl std::fmt::Display for ReplaySnapshotError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TimelineUnavailable => formatter.write_str(
                "This recording's timeline is unavailable. Try opening it again.",
            ),
            Self::StopReplayBeforeOpeningAnother => {
                formatter.write_str("Stop replay before opening another recording.")
            }
            Self::FilterTotalsMismatch => formatter.write_str(
                "Filter rejection totals do not reconcile with retained counts or the active chain.",
            ),
            Self::FilterStageMismatch => formatter.write_str(
                "Per-filter input, retained, rejected, or order values do not reconcile.",
            ),
            Self::FilterRejectionOverflow => {
                formatter.write_str("Per-filter rejection count overflowed.")
            }
            Self::FilterStageSumMismatch => {
                formatter.write_str("Per-filter rejection counts do not sum to the total result.")
            }
        }
    }
}

impl std::error::Error for ReplaySnapshotError {}

#[derive(Clone, Debug, PartialEq)]
pub enum ReplayControllerError {
    ReplayOnly,
    LiveSessionLocked,
    LiveRecordingLocked,
    TransportUnavailable,
    RequestPending,
    NoTimeline,
    InvalidRange(ReplayRangeError),
    InvalidParameters(ReplayParameterError),
    InvalidFilter { source: event_filters::FilterError },
    InvalidSnapshot(ReplaySnapshotError),
    NoSelection,
    NoChanges,
    NoExportPending,
    RequestSequenceExhausted,
}

impl std::fmt::Display for ReplayControllerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReplayOnly => write!(formatter, "Replay is available only for recordings."),
            Self::LiveSessionLocked => {
                write!(formatter, "Replay is unavailable during live capture.")
            }
            Self::LiveRecordingLocked => {
                write!(formatter, "Replay is unavailable while recording.")
            }
            Self::TransportUnavailable => write!(formatter, "Replay is not connected."),
            Self::RequestPending => write!(formatter, "A replay change is already in progress."),
            Self::NoTimeline => {
                write!(formatter, "No replay timeline is ready.")
            }
            Self::InvalidRange(reason) => write!(formatter, "{reason}"),
            Self::InvalidParameters(reason) => write!(formatter, "{reason}"),
            Self::InvalidSnapshot(reason) => write!(formatter, "{reason}"),
            Self::InvalidFilter { source } => match source {
                event_filters::FilterError::SensorGeometryOverflow
                | event_filters::FilterError::SensorGeometryOutOfBounds
                | event_filters::FilterError::TemporalStateNotConfigured => {
                    write!(formatter, "{source}")
                }
                event_filters::FilterError::FilterCountExceeded => write!(
                    formatter,
                    "At most {MAX_FILTER_COUNT} distinct filters are supported."
                ),
                event_filters::FilterError::DuplicateFilterKind(kind) => write!(
                    formatter,
                    "{} may appear only once in the ordered filter chain.",
                    super::filter::ReplayFilterKind::from(*kind).label()
                ),
                event_filters::FilterError::SensorStateLimitExceeded => {
                    formatter.write_str("This sensor is too large for temporal filters.")
                }
                event_filters::FilterError::FilterStateByteBudgetExceeded => write!(
                    formatter,
                    "Temporal filter state exceeds the {MAX_FILTER_STATE_BYTES}-byte published budget."
                ),
                event_filters::FilterError::InvalidTemporalRange => formatter
                    .write_str("Enter a valid time range. The start must come before the end."),
                event_filters::FilterError::TemporalRangeOutsideReplay => {
                    formatter.write_str("Choose a time range inside the replay.")
                }
                event_filters::FilterError::InvalidSpatialRoi
                | event_filters::FilterError::SpatialRoiOutsideGeometry => formatter.write_str(
                    "The selected area must have a positive size and stay inside the sensor frame.",
                ),
                event_filters::FilterError::ZeroRefractory => formatter
                    .write_str("Per-pixel refractory duration must be at least 1 microsecond."),
                event_filters::FilterError::ZeroNeighborWindow
                | event_filters::FilterError::InvalidNeighborRadius => write!(
                    formatter,
                    "Neighbor time window must be positive and radius must be 1–{MAX_NEIGHBOR_RADIUS} pixels."
                ),
                event_filters::FilterError::InvalidNeighborCount { maximum } => {
                    write!(formatter, "Minimum neighbors must be 1–{maximum}.")
                }
                event_filters::FilterError::EventCoordinateOutsideGeometry { .. } => {
                    write!(
                        formatter,
                        "Event coordinates must stay inside the sensor frame."
                    )
                }
            },
            Self::NoSelection => write!(
                formatter,
                "Select both in and out points before exporting a clip."
            ),
            Self::NoChanges => write!(formatter, "No unapplied filter changes."),
            Self::NoExportPending => write!(formatter, "No clip export is running."),
            Self::RequestSequenceExhausted => write!(
                formatter,
                "Too many replay requests in this session. Restart replay."
            ),
        }
    }
}

impl std::error::Error for ReplayControllerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidRange(reason) => Some(reason),
            Self::InvalidParameters(reason) => Some(reason),
            Self::InvalidFilter { source } => Some(source),
            Self::InvalidSnapshot(reason) => Some(reason),
            _ => None,
        }
    }
}

impl From<PlaybackSelectionError> for ReplayControllerError {
    fn from(source: PlaybackSelectionError) -> Self {
        Self::InvalidRange(ReplayRangeError::PlaybackSelection { source })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayHostContext {
    pub source: Source,
    pub live_session_active: bool,
    pub live_recording_active: bool,
    pub replay_session_active: bool,
    pub replay_completed: bool,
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
            replay_completed: false,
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

pub const REQUEST_DISPATCH_DEADLINE: Duration = Duration::from_secs(5);
pub const REQUEST_RESULT_DEADLINE: Duration = Duration::from_secs(30);
pub const REQUEST_CANCEL_DEADLINE: Duration = Duration::from_secs(10);
