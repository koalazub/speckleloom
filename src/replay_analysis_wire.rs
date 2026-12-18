use std::path::PathBuf;

use event_filters::{
    FilterError, PlaybackRateError, PlaybackSelectionError, validate_filter_identity,
};
use native_stream_types::SensorGeometryError;

use crate::{
    capture_protocol::{
        replay_wire::{
            self, ReplayExportProgressFields, ReplayFilterDecodeError, ReplayPacketEncodeError,
            ReplayReceiptDecodeError,
        },
        wire,
    },
    replay_analysis_ui::{
        ClipExportMode, ClipExportProgress, ClipExportReceipt, ClipInputIdentity,
        DEFAULT_PLAYBACK_RATE, MAX_FILTER_COUNT, PlaybackSelection, ReplayAnalysisOutcome,
        ReplayAnalysisProgressEvent, ReplayAnalysisReady, ReplayAnalysisRequest,
        ReplayAnalysisResult, ReplayAnalysisSnapshot, ReplayControllerError,
        ReplayExportCancelRequest, ReplayFilterChain, ReplayFilterCounts, ReplayFilterKind,
        ReplayFilterSpec, ReplayFilterStageCounts, ReplayOperation, ReplayRequestId,
        ReplaySessionGeneration, ReplayTimelineDescriptor, SensorGeometry, SensorTimeBounds,
        SensorTimeRange, validate_playback_rate,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FilterDecodeContext {
    Chain,
    Counts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReplaySensorTimeBoundaryError {
    source: replay_wire::SensorTimeBoundaryError,
}

impl std::fmt::Display for ReplaySensorTimeBoundaryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.source)
    }
}

impl std::error::Error for ReplaySensorTimeBoundaryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

impl From<replay_wire::SensorTimeBoundaryError> for ReplaySensorTimeBoundaryError {
    fn from(source: replay_wire::SensorTimeBoundaryError) -> Self {
        Self { source }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ReplayWireError {
    SensorTimeBoundary {
        name: &'static str,
        source: ReplaySensorTimeBoundaryError,
    },
    PathNotUtf8 {
        name: &'static str,
    },
    InvalidRange {
        source: PlaybackSelectionError,
    },
    FilterEncoding {
        source: FilterError,
    },
    FilterChainInvalid {
        source: FilterError,
    },
    FilterDecode {
        context: FilterDecodeContext,
        error: ReplayFilterDecodeError,
    },
    GenerationRequestZero,
    CancelGenerationRequestZero {
        generation: u64,
        request_id: u64,
    },
    InvalidPlaybackRate {
        source: PlaybackRateError,
    },
    RequestContext {
        generation: u64,
        request_id: u64,
        source: Box<ReplayWireError>,
    },
    GenerationContext {
        generation: u64,
        source: Box<ReplayWireError>,
    },
    PacketRejected {
        source: ReplayPacketEncodeError,
    },
    RelocatedPathMismatch,
    SnapshotMissingTimeline,
    SnapshotMissingSourcePath,
    InvalidSensorTimeBounds {
        source: PlaybackSelectionError,
    },
    InvalidGeometry {
        source: SensorGeometryError,
    },
    PlaybackSelectionMismatch {
        source: PlaybackSelectionError,
    },
    InvalidSnapshot {
        source: ReplayControllerError,
    },
    FilterCountsTooManyStages,
    InvalidFilterCountTotals,
    ReceiptDecode {
        error: ReplayReceiptDecodeError,
    },
    UnexpectedPayload {
        expected: &'static str,
    },
    ReadyGenerationZero,
    ReadySnapshotMissing,
    UnknownOutcome {
        enum_name: &'static str,
        raw: u16,
    },
    ExportProgressMissing,
    InvalidExportProgress,
    ResultIdsZero,
    AppliedSnapshotMissing,
    ExportedReceiptMissing,
}

impl std::fmt::Display for ReplayWireError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SensorTimeBoundary { name, .. } => write!(
                formatter,
                "{name} exceeds the 2^64 exclusive sensor-time boundary"
            ),
            Self::PathNotUtf8 { name } => write!(formatter, "{name} is not valid UTF-8"),
            Self::InvalidRange { source } => {
                write!(formatter, "invalid replay sensor-time range: {source}")
            }
            Self::FilterEncoding { source } => match source {
                FilterError::InvalidTemporalRange => {
                    write!(formatter, "invalid replay sensor-time range: {source}")
                }
                FilterError::InvalidSpatialRoi => formatter.write_str(
                    "replay spatial ROI must have positive area inside coordinate bounds",
                ),
                FilterError::ZeroRefractory => {
                    formatter.write_str("replay refractory duration must be positive")
                }
                FilterError::ZeroNeighborWindow | FilterError::InvalidNeighborRadius => {
                    formatter.write_str("replay neighbor window or radius is outside bounds")
                }
                FilterError::InvalidNeighborCount { .. } => {
                    formatter.write_str("replay neighbor count is outside its radius bound")
                }
                other => write!(formatter, "invalid replay filter: {other}"),
            },
            Self::FilterChainInvalid { source } => match source {
                FilterError::FilterCountExceeded => {
                    formatter.write_str("replay filter chain exceeds five filters")
                }
                FilterError::DuplicateFilterKind(_) => {
                    formatter.write_str("replay filter chain contains a duplicate filter kind")
                }
                other => write!(formatter, "invalid replay filter chain: {other}"),
            },
            Self::FilterDecode { context, error } => match (*context, *error) {
                (FilterDecodeContext::Chain, ReplayFilterDecodeError::UnknownKind(error)) => {
                    write!(
                        formatter,
                        "unknown replay filter kind {} discriminant {}",
                        error.enum_name, error.raw
                    )
                }
                (FilterDecodeContext::Counts, ReplayFilterDecodeError::UnknownKind(error)) => {
                    write!(
                        formatter,
                        "unknown replay filter count kind {} discriminant {}",
                        error.enum_name, error.raw
                    )
                }
                (_, ReplayFilterDecodeError::EndExceedsSensorBoundary) => formatter.write_str(
                    "temporal range end exceeds the 2^64 exclusive sensor-time boundary",
                ),
                (FilterDecodeContext::Chain, ReplayFilterDecodeError::ChainTooLong) => {
                    formatter.write_str("replay filter chain exceeds five filters")
                }
                (FilterDecodeContext::Counts, ReplayFilterDecodeError::ChainTooLong) => {
                    formatter.write_str("replay filter counts exceed five stages")
                }
            },
            Self::GenerationRequestZero => {
                formatter.write_str("replay generation and request ID must be nonzero")
            }
            Self::CancelGenerationRequestZero {
                generation,
                request_id,
            } => write!(
                formatter,
                "replay generation {generation}, request {request_id}: replay cancel generation and request ID must be nonzero"
            ),
            Self::InvalidPlaybackRate { source } => write!(formatter, "{source}"),
            Self::RequestContext {
                generation,
                request_id,
                source,
            } => write!(
                formatter,
                "replay generation {generation}, request {request_id}: {source}"
            ),
            Self::GenerationContext { generation, source } => {
                write!(formatter, "replay generation {generation}: {source}")
            }
            Self::PacketRejected { source } => write!(formatter, "{source}"),
            Self::RelocatedPathMismatch => {
                formatter.write_str("relocated replay source path does not match the request path")
            }
            Self::SnapshotMissingTimeline => formatter.write_str("replay snapshot has no timeline"),
            Self::SnapshotMissingSourcePath => {
                formatter.write_str("replay snapshot has no source path")
            }
            Self::InvalidSensorTimeBounds { source } => {
                write!(formatter, "invalid replay sensor-time bounds: {source}")
            }
            Self::InvalidGeometry { source } => {
                write!(formatter, "invalid replay geometry: {source}")
            }
            Self::PlaybackSelectionMismatch { source } => {
                write!(formatter, "mismatched replay in and out points: {source}")
            }
            Self::InvalidSnapshot { source } => {
                write!(formatter, "invalid replay snapshot: {source}")
            }
            Self::FilterCountsTooManyStages => {
                formatter.write_str("replay filter counts exceed five stages")
            }
            Self::InvalidFilterCountTotals => {
                formatter.write_str("invalid replay filter count totals")
            }
            Self::ReceiptDecode { error } => match error {
                ReplayReceiptDecodeError::InputIdentity => {
                    formatter.write_str("clip receipt has no input identity")
                }
                ReplayReceiptDecodeError::InputPath => {
                    formatter.write_str("clip receipt has no input path")
                }
                ReplayReceiptDecodeError::OutputPath => {
                    formatter.write_str("clip receipt has no output path")
                }
                ReplayReceiptDecodeError::UnknownClipMode(error) => write!(
                    formatter,
                    "clip receipt has unknown clip export mode {} discriminant {}",
                    error.enum_name, error.raw
                ),
            },
            Self::UnexpectedPayload { expected } => {
                write!(formatter, "expected {expected} payload")
            }
            Self::ReadyGenerationZero => {
                formatter.write_str("replay-ready generation must be nonzero")
            }
            Self::ReadySnapshotMissing => formatter.write_str("replay-ready snapshot is missing"),
            Self::UnknownOutcome { enum_name, raw } => write!(
                formatter,
                "unknown replay-analysis outcome {enum_name} discriminant {raw}"
            ),
            Self::ExportProgressMissing => formatter.write_str("replay export progress is missing"),
            Self::InvalidExportProgress => formatter.write_str("invalid replay export progress"),
            Self::ResultIdsZero => {
                formatter.write_str("replay result generation and request ID must be nonzero")
            }
            Self::AppliedSnapshotMissing => {
                formatter.write_str("applied replay result has no snapshot")
            }
            Self::ExportedReceiptMissing => {
                formatter.write_str("exported replay result has no receipt")
            }
        }
    }
}

impl std::error::Error for ReplayWireError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::SensorTimeBoundary { source, .. } => Some(source),
            Self::InvalidRange { source }
            | Self::InvalidSensorTimeBounds { source }
            | Self::PlaybackSelectionMismatch { source } => Some(source),
            Self::FilterEncoding { source } | Self::FilterChainInvalid { source } => Some(source),
            Self::FilterDecode { error, .. } => Some(error),
            Self::InvalidPlaybackRate { source } => Some(source),
            Self::InvalidGeometry { source } => Some(source),
            Self::InvalidSnapshot { source } => Some(source),
            Self::RequestContext { source, .. } | Self::GenerationContext { source, .. } => {
                Some(source.as_ref())
            }
            Self::PacketRejected { source } => Some(source),
            Self::ReceiptDecode { error } => Some(error),
            Self::PathNotUtf8 { .. }
            | Self::GenerationRequestZero
            | Self::CancelGenerationRequestZero { .. }
            | Self::RelocatedPathMismatch
            | Self::SnapshotMissingTimeline
            | Self::SnapshotMissingSourcePath
            | Self::FilterCountsTooManyStages
            | Self::InvalidFilterCountTotals
            | Self::UnexpectedPayload { .. }
            | Self::ReadyGenerationZero
            | Self::ReadySnapshotMissing
            | Self::UnknownOutcome { .. }
            | Self::ExportProgressMissing
            | Self::InvalidExportProgress
            | Self::ResultIdsZero
            | Self::AppliedSnapshotMissing
            | Self::ExportedReceiptMissing => None,
        }
    }
}

impl From<ReplayWireError> for String {
    fn from(error: ReplayWireError) -> Self {
        error.to_string()
    }
}

fn sensor_time_halves(value: u128, name: &'static str) -> Result<(u64, u64), ReplayWireError> {
    replay_wire::split_sensor_time_end(value)
        .map_err(ReplaySensorTimeBoundaryError::from)
        .map_err(|source| ReplayWireError::SensorTimeBoundary { name, source })
}

fn sensor_time_from_halves(
    high: u64,
    low: u64,
    name: &'static str,
) -> Result<u128, ReplayWireError> {
    replay_wire::join_sensor_time_end(high, low)
        .map_err(ReplaySensorTimeBoundaryError::from)
        .map_err(|source| ReplayWireError::SensorTimeBoundary { name, source })
}

fn path_text<'a>(
    path: &'a std::path::Path,
    name: &'static str,
) -> Result<&'a str, ReplayWireError> {
    path.to_str().ok_or(ReplayWireError::PathNotUtf8 { name })
}

fn validate_range(start_us: u64, end_us_exclusive: u128) -> Result<(), ReplayWireError> {
    SensorTimeRange::new(start_us, end_us_exclusive)
        .map(|_| ())
        .map_err(|source| ReplayWireError::InvalidRange { source })
}

fn filter_fields(filter: &ReplayFilterSpec) -> Result<event_filters::FilterSpec, ReplayWireError> {
    let spec = filter.filter_spec();
    spec.validate_encoding()
        .map_err(|source| ReplayWireError::FilterEncoding { source })?;
    Ok(spec)
}

fn filter_decode_error(
    context: FilterDecodeContext,
    error: ReplayFilterDecodeError,
) -> ReplayWireError {
    ReplayWireError::FilterDecode { context, error }
}

fn encode_filter_chain<'a>(
    builder: &mut flatbuffers::FlatBufferBuilder<'a>,
    chain: &ReplayFilterChain,
) -> Result<
    Option<
        flatbuffers::WIPOffset<
            flatbuffers::Vector<'a, flatbuffers::ForwardsUOffset<wire::ReplayFilterSpec<'a>>>,
        >,
    >,
    ReplayWireError,
> {
    let specs = chain
        .filters
        .iter()
        .map(ReplayFilterSpec::filter_spec)
        .collect::<Vec<_>>();
    validate_filter_identity(&specs)
        .map_err(|source| ReplayWireError::FilterChainInvalid { source })?;
    let mut fields = Vec::with_capacity(chain.filters.len());
    for filter in &chain.filters {
        fields.push(filter_fields(filter)?);
    }
    if fields.is_empty() {
        Ok(None)
    } else {
        Ok(Some(replay_wire::encode_replay_filter_vector(
            builder, &fields,
        )))
    }
}

fn decode_filter_chain(
    values: Option<
        flatbuffers::Vector<'_, flatbuffers::ForwardsUOffset<wire::ReplayFilterSpec<'_>>>,
    >,
) -> Result<ReplayFilterChain, ReplayWireError> {
    let specs = replay_wire::decode_replay_filter_chain(values)
        .map_err(|error| filter_decode_error(FilterDecodeContext::Chain, error))?;
    validate_filter_identity(&specs)
        .map_err(|source| ReplayWireError::FilterChainInvalid { source })?;
    Ok(ReplayFilterChain {
        filters: specs
            .into_iter()
            .map(ReplayFilterSpec::from_filter_spec)
            .collect(),
    })
}

pub(crate) fn encode_request(request: &ReplayAnalysisRequest) -> Result<Vec<u8>, ReplayWireError> {
    encode_request_payload(request).map_err(|source| ReplayWireError::RequestContext {
        generation: request.generation.0,
        request_id: request.request_id.0,
        source: Box::new(source),
    })
}

fn encode_request_payload(request: &ReplayAnalysisRequest) -> Result<Vec<u8>, ReplayWireError> {
    if request.generation.0 == 0 || request.request_id.0 == 0 {
        return Err(ReplayWireError::GenerationRequestZero);
    }
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let input_path = builder.create_string(path_text(&request.input_path, "replay input path")?);
    let mut args = wire::ReplayAnalysisRequestArgs {
        generation: request.generation.0,
        request_id: request.request_id.0,
        input_path: Some(input_path),
        clip_mode: wire::ClipExportMode::OriginalEvents,
        rate: DEFAULT_PLAYBACK_RATE,
        ..Default::default()
    };
    let mut range_end_us_exclusive = 0_u128;
    match &request.operation {
        ReplayOperation::SetPlayback { playing } => {
            args.operation = wire::ReplayOperationKind::SetPlayback;
            args.playing = *playing;
        }
        ReplayOperation::SetRate { rate } => {
            args.operation = wire::ReplayOperationKind::SetRate;
            args.rate = validate_playback_rate(*rate)
                .map_err(|source| ReplayWireError::InvalidPlaybackRate { source })?;
        }
        ReplayOperation::Seek {
            sensor_time_us,
            reset_temporal_state,
        } => {
            args.operation = wire::ReplayOperationKind::Seek;
            args.sensor_time_us = *sensor_time_us;
            args.reset_temporal_state = *reset_temporal_state;
        }
        ReplayOperation::StepBackward {
            from_sensor_time_us,
            to_sensor_time_us,
            reset_temporal_state,
        } => {
            args.operation = wire::ReplayOperationKind::StepBackward;
            args.from_sensor_time_us = *from_sensor_time_us;
            args.to_sensor_time_us = *to_sensor_time_us;
            args.reset_temporal_state = *reset_temporal_state;
        }
        ReplayOperation::StepForward {
            from_sensor_time_us,
            to_sensor_time_us,
            reset_temporal_state,
        } => {
            args.operation = wire::ReplayOperationKind::StepForward;
            args.from_sensor_time_us = *from_sensor_time_us;
            args.to_sensor_time_us = *to_sensor_time_us;
            args.reset_temporal_state = *reset_temporal_state;
        }
        ReplayOperation::SetInPoint { sensor_time_us } => {
            args.operation = wire::ReplayOperationKind::SetInPoint;
            args.sensor_time_us = *sensor_time_us;
        }
        ReplayOperation::SetOutPoint { end_us_exclusive } => {
            args.operation = wire::ReplayOperationKind::SetOutPoint;
            range_end_us_exclusive = *end_us_exclusive;
        }
        ReplayOperation::SetRange { range } => {
            validate_range(range.start_us, range.end_us_exclusive)?;
            args.operation = wire::ReplayOperationKind::SetRange;
            args.range_start_us = range.start_us;
            range_end_us_exclusive = range.end_us_exclusive;
        }
        ReplayOperation::SelectRange { range } => {
            validate_range(range.start_us, range.end_us_exclusive)?;
            args.operation = wire::ReplayOperationKind::SelectRange;
            args.range_start_us = range.start_us;
            range_end_us_exclusive = range.end_us_exclusive;
        }
        ReplayOperation::SetPlaybackLoop { enabled } => {
            args.operation = wire::ReplayOperationKind::SetPlaybackLoop;
            args.playing = *enabled;
        }
        ReplayOperation::SetFilters {
            filters,
            preserve_original_events,
            reset_temporal_state,
        } => {
            args.operation = wire::ReplayOperationKind::SetFilters;
            args.preserve_original_events = *preserve_original_events;
            args.reset_temporal_state = *reset_temporal_state;
            args.filters = encode_filter_chain(&mut builder, filters)?;
        }
        ReplayOperation::SetBypass {
            bypassed,
            preserve_original_events,
            reset_temporal_state,
        } => {
            args.operation = wire::ReplayOperationKind::SetBypass;
            args.bypassed = *bypassed;
            args.preserve_original_events = *preserve_original_events;
            args.reset_temporal_state = *reset_temporal_state;
        }
        ReplayOperation::ResetFilters {
            preserve_original_events,
            reset_temporal_state,
        } => {
            args.operation = wire::ReplayOperationKind::ResetFilters;
            args.preserve_original_events = *preserve_original_events;
            args.reset_temporal_state = *reset_temporal_state;
        }
        ReplayOperation::ExportClip {
            range,
            mode,
            filter_specs,
            output_path: path,
            source_generation: source,
        } => {
            args.operation = wire::ReplayOperationKind::ExportClip;
            validate_range(range.start_us, range.end_us_exclusive)?;
            args.range_start_us = range.start_us;
            range_end_us_exclusive = range.end_us_exclusive;
            args.clip_mode = match mode {
                ClipExportMode::OriginalEvents => wire::ClipExportMode::OriginalEvents,
                ClipExportMode::FilteredDerived => wire::ClipExportMode::FilteredDerived,
            };
            args.output_path = Some(builder.create_string(path_text(path, "clip output path")?));
            args.source_generation = source.0;
            args.filters = encode_filter_chain(&mut builder, filter_specs)?;
        }
        ReplayOperation::RelocateSource { path } => {
            if *path != request.input_path {
                return Err(ReplayWireError::RelocatedPathMismatch);
            }
            args.operation = wire::ReplayOperationKind::RelocateSource;
        }
    }
    let (range_end_us_exclusive_hi, range_end_us_exclusive_lo) =
        sensor_time_halves(range_end_us_exclusive, "request range end")?;
    args.range_end_us_exclusive_hi = range_end_us_exclusive_hi;
    args.range_end_us_exclusive_lo = range_end_us_exclusive_lo;
    let request_offset = wire::ReplayAnalysisRequest::create(&mut builder, &args);
    replay_wire::encode_replay_packet(
        &mut builder,
        wire::Payload::ReplayAnalysisRequest,
        request_offset.as_union_value(),
        "replay-analysis packet rejected",
    )
    .map_err(|source| ReplayWireError::PacketRejected { source })
}

pub(crate) fn encode_cancel(
    request: &ReplayExportCancelRequest,
) -> Result<Vec<u8>, ReplayWireError> {
    if request.generation.0 == 0 || request.export_request_id.0 == 0 {
        return Err(ReplayWireError::CancelGenerationRequestZero {
            generation: request.generation.0,
            request_id: request.export_request_id.0,
        });
    }
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let payload = wire::ReplayExportCancelRequest::create(
        &mut builder,
        &wire::ReplayExportCancelRequestArgs {
            generation: request.generation.0,
            export_request_id: request.export_request_id.0,
        },
    );
    replay_wire::encode_replay_packet(
        &mut builder,
        wire::Payload::ReplayExportCancelRequest,
        payload.as_union_value(),
        "replay-analysis packet rejected",
    )
    .map_err(|source| ReplayWireError::PacketRejected { source })
}

fn decode_snapshot(
    value: wire::ReplayAnalysisSnapshot<'_>,
) -> Result<ReplayAnalysisSnapshot, ReplayWireError> {
    let timeline_wire = value
        .timeline()
        .ok_or(ReplayWireError::SnapshotMissingTimeline)?;
    let timeline = replay_wire::decode_replay_timeline(timeline_wire);
    let source_path = timeline
        .source_path
        .ok_or(ReplayWireError::SnapshotMissingSourcePath)?;
    let sensor_time_range = SensorTimeBounds::new(timeline.start_us, timeline.end_us_inclusive)
        .map_err(|source| ReplayWireError::InvalidSensorTimeBounds { source })?;
    let geometry = SensorGeometry::new(timeline.width, timeline.height)
        .map_err(|source| ReplayWireError::InvalidGeometry { source })?;
    let out_point = if timeline.has_out_point {
        Some(sensor_time_from_halves(
            timeline.out_point_us_exclusive_hi,
            timeline.out_point_us_exclusive_lo,
            "out point",
        )?)
    } else {
        None
    };
    let playback = PlaybackSelection::from_endpoints(timeline.in_point_us, out_point)
        .map_err(|source| ReplayWireError::PlaybackSelectionMismatch { source })?;
    let snapshot = ReplayAnalysisSnapshot {
        timeline: ReplayTimelineDescriptor {
            source_path: PathBuf::from(source_path),
            sensor_time_range,
            cursor_us: timeline.cursor_us,
            playing: timeline.playing,
            playback_loop: timeline.playback_loop,
            playback,
            previous_step_target_us: timeline.previous_step_target_us,
            next_step_target_us: timeline.next_step_target_us,
            geometry,
            rate: timeline.rate,
            activity_on: timeline.activity_on,
            activity_off: timeline.activity_off,
        },
        filters: decode_filter_chain(value.filters())?,
        filters_bypassed: value.filters_bypassed(),
        filter_counts: value
            .filter_counts()
            .map(decode_filter_counts)
            .transpose()?,
    };
    snapshot
        .validate()
        .map_err(|source| ReplayWireError::InvalidSnapshot { source })?;
    Ok(snapshot)
}

fn decode_filter_counts(
    value: wire::ReplayFilterCounts<'_>,
) -> Result<ReplayFilterCounts, ReplayWireError> {
    if value
        .stages()
        .is_some_and(|values| values.len() > MAX_FILTER_COUNT)
    {
        return Err(ReplayWireError::FilterCountsTooManyStages);
    }
    let fields = replay_wire::decode_replay_filter_counts(value)
        .map_err(|error| filter_decode_error(FilterDecodeContext::Counts, error))?;
    let counts = ReplayFilterCounts {
        input_count: fields.input_count,
        retained_count: fields.retained_count,
        rejected_count: fields.rejected_count,
        stages: fields
            .stages
            .into_iter()
            .map(|stage| ReplayFilterStageCounts {
                filter: ReplayFilterKind::from(stage.kind),
                input_count: stage.input_count,
                retained_count: stage.retained_count,
                rejected_count: stage.rejected_count,
            })
            .collect(),
    };
    if counts.retained_count > counts.input_count
        || counts.input_count - counts.retained_count != counts.rejected_count
        || counts.stages.iter().any(|stage| {
            stage.retained_count > stage.input_count
                || stage.input_count - stage.retained_count != stage.rejected_count
        })
    {
        return Err(ReplayWireError::InvalidFilterCountTotals);
    }
    Ok(counts)
}

fn decode_receipt(
    value: wire::ClipExportReceipt<'_>,
) -> Result<ClipExportReceipt, ReplayWireError> {
    let fields = replay_wire::decode_replay_receipt(value)
        .map_err(|error| ReplayWireError::ReceiptDecode { error })?;
    let clip_type = match fields.clip_type {
        replay_wire::ReplayClipExportMode::OriginalEvents => ClipExportMode::OriginalEvents,
        replay_wire::ReplayClipExportMode::FilteredDerived => ClipExportMode::FilteredDerived,
    };
    let end_sensor_time_us_exclusive = sensor_time_from_halves(
        fields.end_sensor_time_us_exclusive_hi,
        fields.end_sensor_time_us_exclusive_lo,
        "clip end",
    )?;
    validate_range(fields.start_sensor_time_us, end_sensor_time_us_exclusive)?;
    Ok(ClipExportReceipt {
        input_identity: ClipInputIdentity {
            path: PathBuf::from(fields.input_path),
            device: fields.input_device,
            inode: fields.input_inode,
            size_bytes: fields.input_size_bytes,
            modified_ns: fields.input_modified_ns,
            capture_id: fields.input_capture_id,
        },
        output_path: PathBuf::from(fields.output_path),
        start_sensor_time_us: fields.start_sensor_time_us,
        end_sensor_time_us_exclusive,
        clip_type,
        events_written: fields.events_written,
        triggers_written: fields.triggers_written,
        decoded_sensor_bytes: fields.decoded_sensor_bytes,
        output_payload_bytes: fields.output_payload_bytes,
        output_file_bytes: fields.output_file_bytes,
        applied_filters_json: fields.applied_filters_json,
    })
}

pub(crate) fn decode_ready_envelope(
    envelope: &wire::Envelope<'_>,
) -> Result<ReplayAnalysisReady, String> {
    decode_ready_envelope_typed(envelope).map_err(String::from)
}

pub(crate) fn decode_ready_envelope_typed(
    envelope: &wire::Envelope<'_>,
) -> Result<ReplayAnalysisReady, ReplayWireError> {
    let value =
        envelope
            .payload_as_replay_analysis_ready()
            .ok_or(ReplayWireError::UnexpectedPayload {
                expected: "ReplayAnalysisReady",
            })?;
    decode_ready_payload(value).map_err(|source| ReplayWireError::GenerationContext {
        generation: value.generation(),
        source: Box::new(source),
    })
}

fn decode_ready_payload(
    value: wire::ReplayAnalysisReady<'_>,
) -> Result<ReplayAnalysisReady, ReplayWireError> {
    let generation = value.generation();
    if generation == 0 {
        return Err(ReplayWireError::ReadyGenerationZero);
    }
    let snapshot = decode_snapshot(
        value
            .snapshot()
            .ok_or(ReplayWireError::ReadySnapshotMissing)?,
    )?;
    Ok(ReplayAnalysisReady {
        generation: ReplaySessionGeneration(generation),
        snapshot,
    })
}

pub(crate) fn decode_progress_envelope(
    envelope: &wire::Envelope<'_>,
) -> Result<ReplayAnalysisProgressEvent, String> {
    decode_progress_envelope_typed(envelope).map_err(String::from)
}

pub(crate) fn decode_progress_envelope_typed(
    envelope: &wire::Envelope<'_>,
) -> Result<ReplayAnalysisProgressEvent, ReplayWireError> {
    let value = envelope.payload_as_replay_analysis_progress_event().ok_or(
        ReplayWireError::UnexpectedPayload {
            expected: "ReplayAnalysisProgressEvent",
        },
    )?;
    decode_progress_payload(value).map_err(|source| ReplayWireError::RequestContext {
        generation: value.generation(),
        request_id: value.request_id(),
        source: Box::new(source),
    })
}

fn decode_progress_payload(
    value: wire::ReplayAnalysisProgressEvent<'_>,
) -> Result<ReplayAnalysisProgressEvent, ReplayWireError> {
    let progress = value
        .progress()
        .ok_or(ReplayWireError::ExportProgressMissing)?;
    let progress = ReplayExportProgressFields::from_wire(progress);
    let progress = ClipExportProgress {
        input_events: progress.input_events,
        input_triggers: progress.input_triggers,
        selected_events: progress.selected_events,
        selected_triggers: progress.selected_triggers,
        decoded_sensor_bytes: progress.decoded_sensor_bytes,
        output_payload_bytes: progress.output_payload_bytes,
    };
    if progress.selected_events > progress.input_events
        || progress.selected_triggers > progress.input_triggers
        || value.generation() == 0
        || value.request_id() == 0
    {
        return Err(ReplayWireError::InvalidExportProgress);
    }
    Ok(ReplayAnalysisProgressEvent {
        generation: ReplaySessionGeneration(value.generation()),
        request_id: ReplayRequestId(value.request_id()),
        progress,
    })
}

pub(crate) fn decode_result_envelope(
    envelope: &wire::Envelope<'_>,
) -> Result<ReplayAnalysisResult, String> {
    decode_result_envelope_typed(envelope).map_err(String::from)
}

pub(crate) fn decode_result_envelope_typed(
    envelope: &wire::Envelope<'_>,
) -> Result<ReplayAnalysisResult, ReplayWireError> {
    let value =
        envelope
            .payload_as_replay_analysis_result()
            .ok_or(ReplayWireError::UnexpectedPayload {
                expected: "ReplayAnalysisResult",
            })?;
    decode_result_payload(value).map_err(|source| ReplayWireError::RequestContext {
        generation: value.generation(),
        request_id: value.request_id(),
        source: Box::new(source),
    })
}

fn decode_result_payload(
    value: wire::ReplayAnalysisResult<'_>,
) -> Result<ReplayAnalysisResult, ReplayWireError> {
    if value.generation() == 0 || value.request_id() == 0 {
        return Err(ReplayWireError::ResultIdsZero);
    }
    let outcome =
        replay_wire::ReplayAnalysisOutcomeKind::from_wire(value.outcome()).map_err(|error| {
            ReplayWireError::UnknownOutcome {
                enum_name: error.enum_name,
                raw: error.raw,
            }
        })?;
    let outcome = match outcome {
        replay_wire::ReplayAnalysisOutcomeKind::Applied => ReplayAnalysisOutcome::Applied {
            snapshot: decode_snapshot(
                value
                    .snapshot()
                    .ok_or(ReplayWireError::AppliedSnapshotMissing)?,
            )?,
            temporal_state_reset: value.temporal_state_reset(),
        },
        replay_wire::ReplayAnalysisOutcomeKind::Rejected => ReplayAnalysisOutcome::Rejected(
            value.message().unwrap_or("request rejected").to_owned(),
        ),
        replay_wire::ReplayAnalysisOutcomeKind::Exported => {
            ReplayAnalysisOutcome::Exported(decode_receipt(
                value
                    .receipt()
                    .ok_or(ReplayWireError::ExportedReceiptMissing)?,
            )?)
        }
        replay_wire::ReplayAnalysisOutcomeKind::ExportFailed => {
            ReplayAnalysisOutcome::ExportFailed(
                value.message().unwrap_or("clip export failed").to_owned(),
            )
        }
        replay_wire::ReplayAnalysisOutcomeKind::ExportCancelled => {
            ReplayAnalysisOutcome::ExportCancelled(
                value
                    .message()
                    .unwrap_or("clip export cancelled")
                    .to_owned(),
            )
        }
    };
    Ok(ReplayAnalysisResult {
        generation: ReplaySessionGeneration(value.generation()),
        request_id: ReplayRequestId(value.request_id()),
        outcome,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay_analysis_ui::{
        PerPixelRefractoryFilter, PolarityFilter, SpatialROIFilter, SpatiotemporalNeighborFilter,
        TemporalRangeFilter,
    };
    use event_filters::FilterKind;
    use std::error::Error as _;

    #[test]
    fn relocate_source_encodes_the_new_path() -> Result<(), Box<dyn std::error::Error>> {
        let path = PathBuf::from("/recordings/renamed.mcap");
        let request = ReplayAnalysisRequest {
            generation: ReplaySessionGeneration(3),
            request_id: ReplayRequestId(1),
            input_path: path.clone(),
            operation: ReplayOperation::RelocateSource { path: path.clone() },
        };
        let bytes = encode_request(&request)?;
        let envelope = capture_protocol_core::decode_envelope(&bytes)?;
        let decoded = envelope
            .payload_as_replay_analysis_request()
            .ok_or("relocation request payload is missing")?;
        assert_eq!(
            decoded.operation(),
            wire::ReplayOperationKind::RelocateSource
        );
        assert_eq!(
            decoded.input_path(),
            Some(path.to_str().ok_or("relocation path is not UTF-8")?)
        );
        Ok(())
    }

    #[test]
    fn filter_chain_encodes_all_stages_and_rejects_duplicates()
    -> Result<(), Box<dyn std::error::Error>> {
        let filters = ReplayFilterChain {
            filters: vec![
                ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
                    start_us: 10,
                    end_us_exclusive: 1_000,
                }),
                ReplayFilterSpec::SpatialRoi(SpatialROIFilter {
                    x_min: 1,
                    y_min: 2,
                    x_max_exclusive: 30,
                    y_max_exclusive: 40,
                }),
                ReplayFilterSpec::Polarity(PolarityFilter {
                    include_on: true,
                    include_off: false,
                }),
                ReplayFilterSpec::PerPixelRefractory(PerPixelRefractoryFilter {
                    refractory_us: 25,
                }),
                ReplayFilterSpec::SpatiotemporalNeighbor(SpatiotemporalNeighborFilter {
                    time_window_us: 50,
                    radius_px: 2,
                    min_neighbors: 8,
                }),
            ],
        };
        let path = PathBuf::from("/recordings/source.mcap");
        let request = ReplayAnalysisRequest {
            generation: ReplaySessionGeneration(3),
            request_id: ReplayRequestId(4),
            input_path: path,
            operation: ReplayOperation::SetFilters {
                filters: filters.clone(),
                preserve_original_events: true,
                reset_temporal_state: true,
            },
        };
        let bytes = encode_request(&request)?;
        let envelope = capture_protocol_core::decode_envelope(&bytes)?;
        let decoded = envelope
            .payload_as_replay_analysis_request()
            .ok_or("filter request payload is missing")?;
        assert_eq!(decoded.operation(), wire::ReplayOperationKind::SetFilters);
        let stages = replay_wire::decode_replay_filter_chain(decoded.filters())
            .map_err(|error| filter_decode_error(FilterDecodeContext::Chain, error))?;
        assert_eq!(stages.len(), 5);
        let first = filters.filters.first().ok_or("first filter is missing")?;
        let last = filters.filters.get(4).ok_or("fifth filter is missing")?;
        let first_spec = filter_fields(first)?;
        let last_spec = filter_fields(last)?;
        assert_eq!(stages.first(), Some(&first_spec));
        assert_eq!(stages.get(4), Some(&last_spec));

        let duplicate = ReplayAnalysisRequest {
            generation: ReplaySessionGeneration(3),
            request_id: ReplayRequestId(5),
            input_path: PathBuf::from("/recordings/source.mcap"),
            operation: ReplayOperation::SetFilters {
                filters: ReplayFilterChain {
                    filters: vec![
                        ReplayFilterSpec::Polarity(PolarityFilter {
                            include_on: true,
                            include_off: false,
                        }),
                        ReplayFilterSpec::Polarity(PolarityFilter {
                            include_on: false,
                            include_off: true,
                        }),
                    ],
                },
                preserve_original_events: true,
                reset_temporal_state: true,
            },
        };
        let error = match encode_request(&duplicate) {
            Ok(_) => return Err("duplicate filter kind was accepted".into()),
            Err(error) => error,
        };
        let ReplayWireError::RequestContext {
            generation,
            request_id,
            source,
        } = &error
        else {
            return Err(format!("expected request context error, got {error:?}").into());
        };
        assert_eq!((*generation, *request_id), (3, 5));
        assert!(matches!(
            source.as_ref(),
            ReplayWireError::FilterChainInvalid {
                source: FilterError::DuplicateFilterKind(FilterKind::Polarity)
            }
        ));
        assert!(error.source().is_some());
        assert!(error.to_string().contains("duplicate filter kind"));
        Ok(())
    }

    #[test]
    fn mismatched_in_and_out_points_are_rejected_at_decode()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut builder = flatbuffers::FlatBufferBuilder::new();
        let source = builder.create_string("/recordings/source.mcap");
        let timeline = wire::ReplayTimelineDescriptor::create(
            &mut builder,
            &wire::ReplayTimelineDescriptorArgs {
                source_path: Some(source),
                start_us: 0,
                end_us_inclusive: 1_000,
                cursor_us: 500,
                playing: false,
                has_in_point: true,
                in_point_us: 800,
                has_out_point: true,
                out_point_us_exclusive_hi: 0,
                out_point_us_exclusive_lo: 200,
                width: 320,
                height: 240,
                rate: 1.0,
                ..Default::default()
            },
        );
        let snapshot = wire::ReplayAnalysisSnapshot::create(
            &mut builder,
            &wire::ReplayAnalysisSnapshotArgs {
                timeline: Some(timeline),
                ..Default::default()
            },
        );
        let ready = wire::ReplayAnalysisReady::create(
            &mut builder,
            &wire::ReplayAnalysisReadyArgs {
                generation: 1,
                snapshot: Some(snapshot),
            },
        );
        let bytes = replay_wire::encode_replay_packet(
            &mut builder,
            wire::Payload::ReplayAnalysisReady,
            ready.as_union_value(),
            "replay-analysis packet rejected",
        )
        .map_err(|source| ReplayWireError::PacketRejected { source })?;
        let envelope = capture_protocol_core::decode_envelope(&bytes)?;
        let error = match decode_ready_envelope_typed(&envelope) {
            Ok(_) => return Err("mismatched points were accepted".into()),
            Err(error) => error,
        };
        assert!(matches!(
            &error,
            ReplayWireError::GenerationContext {
                generation: 1,
                source,
            } if matches!(
                source.as_ref(),
                ReplayWireError::PlaybackSelectionMismatch {
                    source: PlaybackSelectionError::EmptyRange {
                        start_us: 800,
                        end_us_exclusive: 200
                    }
                }
            )
        ));
        assert!(error.source().is_some());
        assert!(
            error
                .to_string()
                .contains("mismatched replay in and out points")
        );
        let message = match decode_ready_envelope(&envelope) {
            Ok(_) => return Err("string boundary accepted mismatched points".into()),
            Err(message) => message,
        };
        assert!(message.contains("mismatched replay in and out points"));
        Ok(())
    }

    #[test]
    fn filter_decode_errors_preserve_typed_sources()
    -> Result<(), Box<dyn std::error::Error>> {
        let unknown = capture_protocol_core::UnknownWireEnum {
            enum_name: "ReplayFilterKind",
            raw: 250,
        };
        let mut builder = flatbuffers::FlatBufferBuilder::new();
        let source_path = builder.create_string("/recordings/source.mcap");
        let timeline = wire::ReplayTimelineDescriptor::create(
            &mut builder,
            &wire::ReplayTimelineDescriptorArgs {
                source_path: Some(source_path),
                start_us: 0,
                end_us_inclusive: 1_000,
                cursor_us: 0,
                width: 320,
                height: 240,
                rate: 1.0,
                ..Default::default()
            },
        );
        let filter = wire::ReplayFilterSpec::create(
            &mut builder,
            &wire::ReplayFilterSpecArgs {
                kind: wire::ReplayFilterKind(250),
                ..Default::default()
            },
        );
        let filter_offsets = vec![filter];
        let filters = builder.create_vector(&filter_offsets);
        let snapshot = wire::ReplayAnalysisSnapshot::create(
            &mut builder,
            &wire::ReplayAnalysisSnapshotArgs {
                timeline: Some(timeline),
                filters: Some(filters),
                ..Default::default()
            },
        );
        let ready = wire::ReplayAnalysisReady::create(
            &mut builder,
            &wire::ReplayAnalysisReadyArgs {
                generation: 1,
                snapshot: Some(snapshot),
            },
        );
        let bytes = replay_wire::encode_replay_packet(
            &mut builder,
            wire::Payload::ReplayAnalysisReady,
            ready.as_union_value(),
            "replay-analysis packet rejected",
        )
        .map_err(|source| ReplayWireError::PacketRejected { source })?;
        let envelope = capture_protocol_core::decode_envelope(&bytes)?;
        let error = match decode_ready_envelope_typed(&envelope) {
            Ok(_) => return Err("unknown filter kind was accepted".into()),
            Err(error) => error,
        };
        let ReplayWireError::GenerationContext { generation, source } = &error else {
            return Err(format!("expected generation context error, got {error:?}").into());
        };
        assert_eq!(*generation, 1);
        assert_eq!(
            source.as_ref().to_string(),
            "unknown replay filter kind ReplayFilterKind discriminant 250"
        );
        let filter_source = std::error::Error::source(source.as_ref())
            .ok_or("filter decode error must expose its typed source")?;
        let filter_error = filter_source
            .downcast_ref::<ReplayFilterDecodeError>()
            .ok_or("filter decode source must be a typed ReplayFilterDecodeError")?;
        assert_eq!(*filter_error, ReplayFilterDecodeError::UnknownKind(unknown));
        let wire_source = std::error::Error::source(filter_error)
            .ok_or("unknown filter kind must expose its wire enum source")?;
        assert_eq!(
            wire_source.downcast_ref::<capture_protocol_core::UnknownWireEnum>(),
            Some(&unknown)
        );
        Ok(())
    }

    #[test]
    fn receipt_decode_errors_preserve_typed_sources()
    -> Result<(), Box<dyn std::error::Error>> {
        let unknown = capture_protocol_core::UnknownWireEnum {
            enum_name: "ClipExportMode",
            raw: 250,
        };
        let mut builder = flatbuffers::FlatBufferBuilder::new();
        let input_path = builder.create_string("/recordings/source.mcap");
        let output_path = builder.create_string("/recordings/clip.mcap");
        let identity = wire::ClipInputIdentity::create(
            &mut builder,
            &wire::ClipInputIdentityArgs {
                path: Some(input_path),
                ..Default::default()
            },
        );
        let receipt = wire::ClipExportReceipt::create(
            &mut builder,
            &wire::ClipExportReceiptArgs {
                input_identity: Some(identity),
                output_path: Some(output_path),
                clip_type: wire::ClipExportMode(250),
                ..Default::default()
            },
        );
        let result = wire::ReplayAnalysisResult::create(
            &mut builder,
            &wire::ReplayAnalysisResultArgs {
                generation: 7,
                request_id: 11,
                outcome: wire::ReplayAnalysisOutcomeKind::Exported,
                snapshot: None,
                temporal_state_reset: false,
                message: None,
                receipt: Some(receipt),
            },
        );
        let bytes = replay_wire::encode_replay_packet(
            &mut builder,
            wire::Payload::ReplayAnalysisResult,
            result.as_union_value(),
            "replay-analysis packet rejected",
        )
        .map_err(|source| ReplayWireError::PacketRejected { source })?;
        let envelope = capture_protocol_core::decode_envelope(&bytes)?;
        let error = match decode_result_envelope_typed(&envelope) {
            Ok(_) => return Err("unknown clip mode was accepted".into()),
            Err(error) => error,
        };
        let ReplayWireError::RequestContext { source, .. } = &error else {
            return Err(format!("expected request context error, got {error:?}").into());
        };
        assert_eq!(
            source.as_ref().to_string(),
            "clip receipt has unknown clip export mode ClipExportMode discriminant 250"
        );
        let receipt_source = std::error::Error::source(source.as_ref())
            .ok_or("receipt decode error must expose its typed source")?;
        let receipt_error = receipt_source
            .downcast_ref::<ReplayReceiptDecodeError>()
            .ok_or("receipt decode source must be a typed ReplayReceiptDecodeError")?;
        assert_eq!(
            *receipt_error,
            ReplayReceiptDecodeError::UnknownClipMode(unknown)
        );
        let wire_source = std::error::Error::source(receipt_error)
            .ok_or("unknown clip export mode must expose its wire enum source")?;
        assert_eq!(
            wire_source.downcast_ref::<capture_protocol_core::UnknownWireEnum>(),
            Some(&unknown)
        );
        Ok(())
    }

    #[test]
    fn sensor_time_boundary_errors_preserve_typed_source_chain()
    -> Result<(), Box<dyn std::error::Error>> {
        let error = match sensor_time_from_halves(2, 0, "out point") {
            Ok(_) => return Err("out-of-range sensor-time boundary was accepted".into()),
            Err(error) => error,
        };
        assert_eq!(
            error.to_string(),
            "out point exceeds the 2^64 exclusive sensor-time boundary"
        );
        let boundary_source = std::error::Error::source(&error)
            .ok_or("sensor-time boundary error must expose its typed source")?;
        let boundary_error = boundary_source
            .downcast_ref::<ReplaySensorTimeBoundaryError>()
            .ok_or("sensor-time boundary source must be a typed ReplaySensorTimeBoundaryError")?;
        let wire_source = std::error::Error::source(boundary_error)
            .ok_or("sensor-time boundary wrapper must expose its wire source")?;
        assert_eq!(
            wire_source.downcast_ref::<replay_wire::SensorTimeBoundaryError>(),
            Some(&replay_wire::SensorTimeBoundaryError::ExceedsExclusiveMaximum)
        );
        Ok(())
    }

    #[test]
    fn replay_packet_rejection_preserves_typed_encode_source()
    -> Result<(), Box<dyn std::error::Error>> {
        let request = ReplayAnalysisRequest {
            generation: ReplaySessionGeneration(3),
            request_id: ReplayRequestId(4),
            input_path: PathBuf::from("a".repeat(capture_protocol_core::MAX_ENVELOPE_BYTES + 1)),
            operation: ReplayOperation::SetPlayback { playing: false },
        };
        let error = match encode_request(&request) {
            Ok(_) => return Err("oversized replay request was accepted".into()),
            Err(error) => error,
        };
        let ReplayWireError::RequestContext { source, .. } = &error else {
            return Err(format!("expected request context error, got {error:?}").into());
        };
        assert_eq!(
            source.as_ref().to_string(),
            format!(
                "replay-analysis packet rejected: {}",
                capture_protocol_core::ProtocolError::TooLarge
            )
        );
        let rejected_source = std::error::Error::source(source.as_ref())
            .ok_or("packet rejection must expose its typed encode source")?;
        let packet_error = rejected_source
            .downcast_ref::<replay_wire::ReplayPacketEncodeError>()
            .ok_or("packet rejection source must be a typed ReplayPacketEncodeError")?;
        let protocol_source = std::error::Error::source(packet_error)
            .ok_or("packet encode error must expose its protocol source")?;
        assert_eq!(
            protocol_source.downcast_ref::<capture_protocol_core::ProtocolError>(),
            Some(&capture_protocol_core::ProtocolError::TooLarge)
        );
        Ok(())
    }
}
