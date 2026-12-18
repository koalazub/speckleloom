use capture_protocol_core::{UnknownWireEnum, wire};
use event_filters::{FilterKind, FilterSpec, MAX_FILTER_COUNT};
use flatbuffers::{FlatBufferBuilder, WIPOffset};

const SENSOR_TIME_END_EXCLUSIVE_MAX: u128 = 1_u128 << 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SensorTimeBoundaryError {
    ExceedsExclusiveMaximum,
}

impl std::fmt::Display for SensorTimeBoundaryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ExceedsExclusiveMaximum => {
                formatter.write_str("exceeds the 2^64 exclusive sensor-time maximum")
            }
        }
    }
}

impl std::error::Error for SensorTimeBoundaryError {}

pub(crate) fn split_sensor_time_end(value: u128) -> Result<(u64, u64), SensorTimeBoundaryError> {
    if value > SENSOR_TIME_END_EXCLUSIVE_MAX {
        return Err(SensorTimeBoundaryError::ExceedsExclusiveMaximum);
    }
    Ok(((value >> 64) as u64, value as u64))
}

pub(crate) fn join_sensor_time_end(high: u64, low: u64) -> Result<u128, SensorTimeBoundaryError> {
    if high > 1 || (high == 1 && low != 0) {
        return Err(SensorTimeBoundaryError::ExceedsExclusiveMaximum);
    }
    Ok((u128::from(high) << 64) | u128::from(low))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReplayPacketEncodeError {
    pub(crate) rejection_context: &'static str,
    pub(crate) source: capture_protocol_core::ProtocolError,
}

impl std::fmt::Display for ReplayPacketEncodeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.rejection_context, self.source)
    }
}

impl std::error::Error for ReplayPacketEncodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

impl From<ReplayPacketEncodeError> for String {
    fn from(error: ReplayPacketEncodeError) -> Self {
        error.to_string()
    }
}

pub(crate) fn encode_replay_packet<E>(
    builder: &mut FlatBufferBuilder<'_>,
    payload_type: wire::Payload,
    payload: WIPOffset<flatbuffers::UnionWIPOffset>,
    rejection_context: &'static str,
) -> Result<Vec<u8>, E>
where
    E: From<ReplayPacketEncodeError>,
{
    capture_protocol_core::encode_packet_bounded(builder, payload_type, payload).map_err(|source| {
        E::from(ReplayPacketEncodeError {
            rejection_context,
            source,
        })
    })
}

pub(crate) fn filter_kind_to_wire(kind: FilterKind) -> wire::ReplayFilterKind {
    match kind {
        FilterKind::TemporalRange => wire::ReplayFilterKind::TemporalRange,
        FilterKind::SpatialRoi => wire::ReplayFilterKind::SpatialRoi,
        FilterKind::Polarity => wire::ReplayFilterKind::Polarity,
        FilterKind::PerPixelRefractory => wire::ReplayFilterKind::PerPixelRefractory,
        FilterKind::SpatiotemporalNeighbor => wire::ReplayFilterKind::SpatiotemporalNeighbor,
    }
}

const FILTER_KINDS: [Option<FilterKind>; 6] = [
    None,
    Some(FilterKind::TemporalRange),
    Some(FilterKind::SpatialRoi),
    Some(FilterKind::Polarity),
    Some(FilterKind::PerPixelRefractory),
    Some(FilterKind::SpatiotemporalNeighbor),
];

pub(crate) fn filter_kind_from_wire(
    kind: wire::ReplayFilterKind,
) -> Result<FilterKind, UnknownWireEnum> {
    let raw = kind.0;
    FILTER_KINDS
        .get(usize::from(raw))
        .copied()
        .flatten()
        .ok_or(UnknownWireEnum {
            enum_name: "ReplayFilterKind",
            raw: u16::from(raw),
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplayClipExportMode {
    OriginalEvents,
    FilteredDerived,
}

const CLIP_EXPORT_MODES: [Option<ReplayClipExportMode>; 2] = [
    Some(ReplayClipExportMode::OriginalEvents),
    Some(ReplayClipExportMode::FilteredDerived),
];

impl ReplayClipExportMode {
    pub(crate) fn from_wire(mode: wire::ClipExportMode) -> Result<Self, UnknownWireEnum> {
        let raw = mode.0;
        CLIP_EXPORT_MODES
            .get(usize::from(raw))
            .copied()
            .flatten()
            .ok_or(UnknownWireEnum {
                enum_name: "ClipExportMode",
                raw: u16::from(raw),
            })
    }

    #[allow(dead_code)]
    pub(crate) const fn to_wire(self) -> wire::ClipExportMode {
        match self {
            Self::OriginalEvents => wire::ClipExportMode::OriginalEvents,
            Self::FilteredDerived => wire::ClipExportMode::FilteredDerived,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplayAnalysisOutcomeKind {
    Applied,
    Rejected,
    Exported,
    ExportFailed,
    ExportCancelled,
}

const ANALYSIS_OUTCOME_KINDS: [Option<ReplayAnalysisOutcomeKind>; 6] = [
    None,
    Some(ReplayAnalysisOutcomeKind::Applied),
    Some(ReplayAnalysisOutcomeKind::Rejected),
    Some(ReplayAnalysisOutcomeKind::Exported),
    Some(ReplayAnalysisOutcomeKind::ExportFailed),
    Some(ReplayAnalysisOutcomeKind::ExportCancelled),
];

impl ReplayAnalysisOutcomeKind {
    pub(crate) fn from_wire(
        outcome: wire::ReplayAnalysisOutcomeKind,
    ) -> Result<Self, UnknownWireEnum> {
        let raw = outcome.0;
        ANALYSIS_OUTCOME_KINDS
            .get(usize::from(raw))
            .copied()
            .flatten()
            .ok_or(UnknownWireEnum {
                enum_name: "ReplayAnalysisOutcomeKind",
                raw: u16::from(raw),
            })
    }

    #[allow(dead_code)]
    pub(crate) const fn to_wire(self) -> wire::ReplayAnalysisOutcomeKind {
        match self {
            Self::Applied => wire::ReplayAnalysisOutcomeKind::Applied,
            Self::Rejected => wire::ReplayAnalysisOutcomeKind::Rejected,
            Self::Exported => wire::ReplayAnalysisOutcomeKind::Exported,
            Self::ExportFailed => wire::ReplayAnalysisOutcomeKind::ExportFailed,
            Self::ExportCancelled => wire::ReplayAnalysisOutcomeKind::ExportCancelled,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum ReplayOperationKind {
    SetPlayback,
    Seek,
    StepBackward,
    StepForward,
    SetInPoint,
    SetOutPoint,
    SetRange,
    SetFilters,
    SetBypass,
    ResetFilters,
    ExportClip,
    SetRate,
    RelocateSource,
    SetPlaybackLoop,
    SelectRange,
}

#[allow(dead_code)]
const OPERATION_KINDS: [Option<ReplayOperationKind>; 16] = [
    None,
    Some(ReplayOperationKind::SetPlayback),
    Some(ReplayOperationKind::Seek),
    Some(ReplayOperationKind::StepBackward),
    Some(ReplayOperationKind::StepForward),
    Some(ReplayOperationKind::SetInPoint),
    Some(ReplayOperationKind::SetOutPoint),
    Some(ReplayOperationKind::SetRange),
    Some(ReplayOperationKind::SetFilters),
    Some(ReplayOperationKind::SetBypass),
    Some(ReplayOperationKind::ResetFilters),
    Some(ReplayOperationKind::ExportClip),
    Some(ReplayOperationKind::SetRate),
    Some(ReplayOperationKind::RelocateSource),
    Some(ReplayOperationKind::SetPlaybackLoop),
    Some(ReplayOperationKind::SelectRange),
];

impl ReplayOperationKind {
    #[allow(dead_code)]
    pub(crate) fn from_wire(operation: wire::ReplayOperationKind) -> Result<Self, UnknownWireEnum> {
        let raw = operation.0;
        OPERATION_KINDS
            .get(usize::from(raw))
            .copied()
            .flatten()
            .ok_or(UnknownWireEnum {
                enum_name: "ReplayOperationKind",
                raw: u16::from(raw),
            })
    }

    #[allow(dead_code)]
    pub(crate) const fn to_wire(self) -> wire::ReplayOperationKind {
        match self {
            Self::SetPlayback => wire::ReplayOperationKind::SetPlayback,
            Self::Seek => wire::ReplayOperationKind::Seek,
            Self::StepBackward => wire::ReplayOperationKind::StepBackward,
            Self::StepForward => wire::ReplayOperationKind::StepForward,
            Self::SetInPoint => wire::ReplayOperationKind::SetInPoint,
            Self::SetOutPoint => wire::ReplayOperationKind::SetOutPoint,
            Self::SetRange => wire::ReplayOperationKind::SetRange,
            Self::SetFilters => wire::ReplayOperationKind::SetFilters,
            Self::SetBypass => wire::ReplayOperationKind::SetBypass,
            Self::ResetFilters => wire::ReplayOperationKind::ResetFilters,
            Self::ExportClip => wire::ReplayOperationKind::ExportClip,
            Self::SetRate => wire::ReplayOperationKind::SetRate,
            Self::RelocateSource => wire::ReplayOperationKind::RelocateSource,
            Self::SetPlaybackLoop => wire::ReplayOperationKind::SetPlaybackLoop,
            Self::SelectRange => wire::ReplayOperationKind::SelectRange,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplayFilterDecodeError {
    UnknownKind(UnknownWireEnum),
    EndExceedsSensorBoundary,
    ChainTooLong,
}

impl std::fmt::Display for ReplayFilterDecodeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownKind(error) => write!(
                formatter,
                "unknown replay filter kind {} discriminant {}",
                error.enum_name, error.raw
            ),
            Self::EndExceedsSensorBoundary => {
                formatter.write_str("temporal range end exceeds the 2^64 sensor boundary")
            }
            Self::ChainTooLong => {
                formatter.write_str("replay snapshot filter chain exceeds five stages")
            }
        }
    }
}

impl std::error::Error for ReplayFilterDecodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::UnknownKind(source) => Some(source),
            Self::EndExceedsSensorBoundary | Self::ChainTooLong => None,
        }
    }
}

fn encode_replay_filter<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    filter: &FilterSpec,
) -> WIPOffset<wire::ReplayFilterSpec<'a>> {
    let mut args = wire::ReplayFilterSpecArgs {
        kind: filter_kind_to_wire(filter.kind()),
        ..Default::default()
    };
    match *filter {
        FilterSpec::TemporalRange {
            start_us,
            end_us_exclusive,
        } => {
            args.start_us = start_us;
            args.end_us_exclusive_hi = (end_us_exclusive >> 64) as u64;
            args.end_us_exclusive_lo = end_us_exclusive as u64;
        }
        FilterSpec::SpatialRoi {
            x_min,
            y_min,
            x_max_exclusive,
            y_max_exclusive,
        } => {
            args.x_min = x_min;
            args.y_min = y_min;
            args.x_max_exclusive = x_max_exclusive;
            args.y_max_exclusive = y_max_exclusive;
        }
        FilterSpec::Polarity {
            include_on,
            include_off,
        } => {
            args.include_on = include_on;
            args.include_off = include_off;
        }
        FilterSpec::PerPixelRefractory { refractory_us } => {
            args.refractory_us = refractory_us;
        }
        FilterSpec::SpatiotemporalNeighbor {
            time_window_us,
            radius_px,
            min_neighbors,
        } => {
            args.time_window_us = time_window_us;
            args.radius_px = radius_px;
            args.min_neighbors = min_neighbors;
        }
    }
    wire::ReplayFilterSpec::create(builder, &args)
}

pub(crate) fn decode_replay_filter(
    value: wire::ReplayFilterSpec<'_>,
) -> Result<FilterSpec, ReplayFilterDecodeError> {
    let kind = filter_kind_from_wire(value.kind()).map_err(ReplayFilterDecodeError::UnknownKind)?;
    match kind {
        FilterKind::TemporalRange => {
            let end_us_exclusive =
                join_sensor_time_end(value.end_us_exclusive_hi(), value.end_us_exclusive_lo())
                    .map_err(|error| match error {
                        SensorTimeBoundaryError::ExceedsExclusiveMaximum => {
                            ReplayFilterDecodeError::EndExceedsSensorBoundary
                        }
                    })?;
            Ok(FilterSpec::TemporalRange {
                start_us: value.start_us(),
                end_us_exclusive,
            })
        }
        FilterKind::SpatialRoi => Ok(FilterSpec::SpatialRoi {
            x_min: value.x_min(),
            y_min: value.y_min(),
            x_max_exclusive: value.x_max_exclusive(),
            y_max_exclusive: value.y_max_exclusive(),
        }),
        FilterKind::Polarity => Ok(FilterSpec::Polarity {
            include_on: value.include_on(),
            include_off: value.include_off(),
        }),
        FilterKind::PerPixelRefractory => Ok(FilterSpec::PerPixelRefractory {
            refractory_us: value.refractory_us(),
        }),
        FilterKind::SpatiotemporalNeighbor => Ok(FilterSpec::SpatiotemporalNeighbor {
            time_window_us: value.time_window_us(),
            radius_px: value.radius_px(),
            min_neighbors: value.min_neighbors(),
        }),
    }
}

pub(crate) fn decode_replay_filter_chain(
    values: Option<
        flatbuffers::Vector<'_, flatbuffers::ForwardsUOffset<wire::ReplayFilterSpec<'_>>>,
    >,
) -> Result<Vec<FilterSpec>, ReplayFilterDecodeError> {
    let Some(values) = values else {
        return Ok(Vec::new());
    };
    if values.len() > MAX_FILTER_COUNT {
        return Err(ReplayFilterDecodeError::ChainTooLong);
    }
    values.iter().map(decode_replay_filter).collect()
}

pub(crate) fn encode_replay_filter_vector<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    filters: &[FilterSpec],
) -> WIPOffset<flatbuffers::Vector<'a, flatbuffers::ForwardsUOffset<wire::ReplayFilterSpec<'a>>>> {
    let offsets = filters
        .iter()
        .map(|filter| encode_replay_filter(builder, filter))
        .collect::<Vec<_>>();
    builder.create_vector(&offsets)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReplayFilterStageFields {
    pub kind: FilterKind,
    pub input_count: u64,
    pub retained_count: u64,
    pub rejected_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReplayFilterCountsFields {
    pub input_count: u64,
    pub retained_count: u64,
    pub rejected_count: u64,
    pub stages: Vec<ReplayFilterStageFields>,
}

pub(crate) fn decode_replay_filter_counts(
    value: wire::ReplayFilterCounts<'_>,
) -> Result<ReplayFilterCountsFields, ReplayFilterDecodeError> {
    let mut stages = Vec::new();
    if let Some(values) = value.stages() {
        for stage in values.iter() {
            let kind = filter_kind_from_wire(stage.kind())
                .map_err(ReplayFilterDecodeError::UnknownKind)?;
            stages.push(ReplayFilterStageFields {
                kind,
                input_count: stage.input_count(),
                retained_count: stage.retained_count(),
                rejected_count: stage.rejected_count(),
            });
        }
    }
    Ok(ReplayFilterCountsFields {
        input_count: value.input_count(),
        retained_count: value.retained_count(),
        rejected_count: value.rejected_count(),
        stages,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReplayTimelineFields {
    pub source_path: Option<String>,
    pub start_us: u64,
    pub end_us_inclusive: u64,
    pub cursor_us: u64,
    pub playing: bool,
    pub playback_loop: bool,
    pub in_point_us: Option<u64>,
    pub has_out_point: bool,
    pub out_point_us_exclusive_hi: u64,
    pub out_point_us_exclusive_lo: u64,
    pub previous_step_target_us: Option<u64>,
    pub next_step_target_us: Option<u64>,
    pub width: u32,
    pub height: u32,
    pub rate: f64,
    pub activity_on: Vec<u32>,
    pub activity_off: Vec<u32>,
}

pub(crate) fn decode_replay_timeline(
    timeline: wire::ReplayTimelineDescriptor<'_>,
) -> ReplayTimelineFields {
    ReplayTimelineFields {
        source_path: timeline.source_path().map(str::to_owned),
        start_us: timeline.start_us(),
        end_us_inclusive: timeline.end_us_inclusive(),
        cursor_us: timeline.cursor_us(),
        playing: timeline.playing(),
        playback_loop: timeline.playback_loop(),
        in_point_us: timeline.has_in_point().then_some(timeline.in_point_us()),
        has_out_point: timeline.has_out_point(),
        out_point_us_exclusive_hi: timeline.out_point_us_exclusive_hi(),
        out_point_us_exclusive_lo: timeline.out_point_us_exclusive_lo(),
        previous_step_target_us: timeline
            .has_previous_step_target()
            .then_some(timeline.previous_step_target_us()),
        next_step_target_us: timeline
            .has_next_step_target()
            .then_some(timeline.next_step_target_us()),
        width: timeline.width(),
        height: timeline.height(),
        rate: timeline.rate(),
        activity_on: match timeline.activity_on() {
            Some(values) => values.iter().collect(),
            None => Vec::new(),
        },
        activity_off: match timeline.activity_off() {
            Some(values) => values.iter().collect(),
            None => Vec::new(),
        },
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReplayExportProgressFields {
    pub input_events: u64,
    pub input_triggers: u64,
    pub selected_events: u64,
    pub selected_triggers: u64,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
}

impl ReplayExportProgressFields {
    pub(crate) fn from_wire(progress: wire::ClipExportProgress<'_>) -> Self {
        Self {
            input_events: progress.input_events(),
            input_triggers: progress.input_triggers(),
            selected_events: progress.selected_events(),
            selected_triggers: progress.selected_triggers(),
            decoded_sensor_bytes: progress.decoded_sensor_bytes(),
            output_payload_bytes: progress.output_payload_bytes(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReplayReceiptFields {
    pub input_path: String,
    pub input_device: u64,
    pub input_inode: u64,
    pub input_size_bytes: u64,
    pub input_modified_ns: u64,
    pub input_capture_id: Option<String>,
    pub output_path: String,
    pub start_sensor_time_us: u64,
    pub end_sensor_time_us_exclusive_hi: u64,
    pub end_sensor_time_us_exclusive_lo: u64,
    pub clip_type: ReplayClipExportMode,
    pub events_written: u64,
    pub triggers_written: u64,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
    pub output_file_bytes: u64,
    pub applied_filters_json: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplayReceiptDecodeError {
    InputIdentity,
    InputPath,
    OutputPath,
    UnknownClipMode(UnknownWireEnum),
}

impl std::fmt::Display for ReplayReceiptDecodeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InputIdentity => formatter.write_str("clip receipt is missing its input identity"),
            Self::InputPath => formatter.write_str("clip receipt is missing its input path"),
            Self::OutputPath => formatter.write_str("clip receipt is missing its output path"),
            Self::UnknownClipMode(error) => write!(
                formatter,
                "clip receipt has unknown clip mode {} discriminant {}",
                error.enum_name, error.raw
            ),
        }
    }
}

impl std::error::Error for ReplayReceiptDecodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::UnknownClipMode(source) => Some(source),
            Self::InputIdentity | Self::InputPath | Self::OutputPath => None,
        }
    }
}

pub(crate) fn decode_replay_receipt(
    value: wire::ClipExportReceipt<'_>,
) -> Result<ReplayReceiptFields, ReplayReceiptDecodeError> {
    let identity = value
        .input_identity()
        .ok_or(ReplayReceiptDecodeError::InputIdentity)?;
    let input_path = identity
        .path()
        .ok_or(ReplayReceiptDecodeError::InputPath)?
        .to_owned();
    let output_path = value
        .output_path()
        .ok_or(ReplayReceiptDecodeError::OutputPath)?
        .to_owned();
    let clip_type = ReplayClipExportMode::from_wire(value.clip_type())
        .map_err(ReplayReceiptDecodeError::UnknownClipMode)?;
    Ok(ReplayReceiptFields {
        input_path,
        input_device: identity.device(),
        input_inode: identity.inode(),
        input_size_bytes: identity.size_bytes(),
        input_modified_ns: identity.modified_ns(),
        input_capture_id: identity.capture_id().map(str::to_owned),
        output_path,
        start_sensor_time_us: value.start_sensor_time_us(),
        end_sensor_time_us_exclusive_hi: value.end_sensor_time_us_exclusive_hi(),
        end_sensor_time_us_exclusive_lo: value.end_sensor_time_us_exclusive_lo(),
        clip_type,
        events_written: value.events_written(),
        triggers_written: value.triggers_written(),
        decoded_sensor_bytes: value.decoded_sensor_bytes(),
        output_payload_bytes: value.output_payload_bytes(),
        output_file_bytes: value.output_file_bytes(),
        applied_filters_json: match value.applied_filters_json() {
            Some(json) => json.to_owned(),
            None => String::new(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_replay_wire_enums_round_trip_every_known_discriminant() {
        for kind in [
            FilterKind::TemporalRange,
            FilterKind::SpatialRoi,
            FilterKind::Polarity,
            FilterKind::PerPixelRefractory,
            FilterKind::SpatiotemporalNeighbor,
        ] {
            assert_eq!(filter_kind_from_wire(filter_kind_to_wire(kind)), Ok(kind));
        }
        for mode in [
            ReplayClipExportMode::OriginalEvents,
            ReplayClipExportMode::FilteredDerived,
        ] {
            assert_eq!(ReplayClipExportMode::from_wire(mode.to_wire()), Ok(mode));
        }
        for outcome in [
            ReplayAnalysisOutcomeKind::Applied,
            ReplayAnalysisOutcomeKind::Rejected,
            ReplayAnalysisOutcomeKind::Exported,
            ReplayAnalysisOutcomeKind::ExportFailed,
            ReplayAnalysisOutcomeKind::ExportCancelled,
        ] {
            assert_eq!(
                ReplayAnalysisOutcomeKind::from_wire(outcome.to_wire()),
                Ok(outcome)
            );
        }
        for operation in [
            ReplayOperationKind::SetPlayback,
            ReplayOperationKind::Seek,
            ReplayOperationKind::StepBackward,
            ReplayOperationKind::StepForward,
            ReplayOperationKind::SetInPoint,
            ReplayOperationKind::SetOutPoint,
            ReplayOperationKind::SetRange,
            ReplayOperationKind::SetFilters,
            ReplayOperationKind::SetBypass,
            ReplayOperationKind::ResetFilters,
            ReplayOperationKind::ExportClip,
            ReplayOperationKind::SetRate,
            ReplayOperationKind::RelocateSource,
            ReplayOperationKind::SetPlaybackLoop,
            ReplayOperationKind::SelectRange,
        ] {
            assert_eq!(
                ReplayOperationKind::from_wire(operation.to_wire()),
                Ok(operation)
            );
        }
    }

    #[test]
    fn closed_replay_wire_enums_reject_unknown_discriminants_with_typed_causes() {
        assert_eq!(
            filter_kind_from_wire(wire::ReplayFilterKind::Unknown),
            Err(UnknownWireEnum {
                enum_name: "ReplayFilterKind",
                raw: 0,
            })
        );
        assert_eq!(
            filter_kind_from_wire(wire::ReplayFilterKind(250)),
            Err(UnknownWireEnum {
                enum_name: "ReplayFilterKind",
                raw: 250,
            })
        );
        assert_eq!(
            ReplayClipExportMode::from_wire(wire::ClipExportMode(250)),
            Err(UnknownWireEnum {
                enum_name: "ClipExportMode",
                raw: 250,
            })
        );
        assert_eq!(
            ReplayAnalysisOutcomeKind::from_wire(wire::ReplayAnalysisOutcomeKind::Unknown),
            Err(UnknownWireEnum {
                enum_name: "ReplayAnalysisOutcomeKind",
                raw: 0,
            })
        );
        assert_eq!(
            ReplayAnalysisOutcomeKind::from_wire(wire::ReplayAnalysisOutcomeKind(250)),
            Err(UnknownWireEnum {
                enum_name: "ReplayAnalysisOutcomeKind",
                raw: 250,
            })
        );
        assert_eq!(
            ReplayOperationKind::from_wire(wire::ReplayOperationKind::Unknown),
            Err(UnknownWireEnum {
                enum_name: "ReplayOperationKind",
                raw: 0,
            })
        );
        assert_eq!(
            ReplayOperationKind::from_wire(wire::ReplayOperationKind(250)),
            Err(UnknownWireEnum {
                enum_name: "ReplayOperationKind",
                raw: 250,
            })
        );
    }

    #[test]
    fn replay_filter_decode_errors_expose_typed_sources() -> Result<(), Box<dyn std::error::Error>> {
        let unknown = UnknownWireEnum {
            enum_name: "ReplayFilterKind",
            raw: 250,
        };
        let error = ReplayFilterDecodeError::UnknownKind(unknown);
        assert_eq!(
            error.to_string(),
            "unknown replay filter kind ReplayFilterKind discriminant 250"
        );
        let source = std::error::Error::source(&error)
            .ok_or("unknown replay filter kind must expose its wire enum source")?;
        assert_eq!(
            source.to_string(),
            "unknown ReplayFilterKind discriminant 250"
        );
        assert_eq!(source.downcast_ref::<UnknownWireEnum>(), Some(&unknown));
        for source_error in [
            ReplayFilterDecodeError::EndExceedsSensorBoundary,
            ReplayFilterDecodeError::ChainTooLong,
        ] {
            assert!(std::error::Error::source(&source_error).is_none());
        }
        Ok(())
    }

    #[test]
    fn replay_receipt_decode_errors_expose_typed_sources()
    -> Result<(), Box<dyn std::error::Error>> {
        let unknown = UnknownWireEnum {
            enum_name: "ClipExportMode",
            raw: 250,
        };
        let error = ReplayReceiptDecodeError::UnknownClipMode(unknown);
        assert_eq!(
            error.to_string(),
            "clip receipt has unknown clip mode ClipExportMode discriminant 250"
        );
        let source = std::error::Error::source(&error)
            .ok_or("unknown clip export mode must expose its wire enum source")?;
        assert_eq!(source.to_string(), "unknown ClipExportMode discriminant 250");
        assert_eq!(source.downcast_ref::<UnknownWireEnum>(), Some(&unknown));
        for source_error in [
            ReplayReceiptDecodeError::InputIdentity,
            ReplayReceiptDecodeError::InputPath,
            ReplayReceiptDecodeError::OutputPath,
        ] {
            assert!(std::error::Error::source(&source_error).is_none());
        }
        Ok(())
    }
}
