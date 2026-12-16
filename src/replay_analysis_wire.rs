use std::path::PathBuf;

use event_filters::FilterKind as EventFilterKind;

use crate::{
    capture_protocol::{
        replay_wire::{
            self, ReplayExportProgressFields, ReplayFilterDecodeError, ReplayFilterFields,
            ReplayReceiptDecodeError,
        },
        wire,
    },
    replay_analysis_ui::{
        ClipExportMode, ClipExportProgress, ClipExportReceipt, ClipInputIdentity,
        DEFAULT_PLAYBACK_RATE, MAX_FILTER_COUNT, MAX_NEIGHBOR_RADIUS, MAX_SENSOR_COORDINATE,
        PerPixelRefractoryFilter, PlaybackSelection, PolarityFilter, ReplayAnalysisOutcome,
        ReplayAnalysisProgressEvent, ReplayAnalysisReady, ReplayAnalysisRequest,
        ReplayAnalysisResult, ReplayAnalysisSnapshot, ReplayExportCancelRequest, ReplayFilterChain,
        ReplayFilterCounts, ReplayFilterKind, ReplayFilterSpec, ReplayFilterStageCounts,
        ReplayOperation, ReplayRequestId, ReplaySessionGeneration, ReplayTimelineDescriptor,
        SensorGeometry, SensorTimeBounds, SensorTimeRange, SpatialROIFilter,
        SpatiotemporalNeighborFilter, TemporalRangeFilter, validate_playback_rate,
    },
};

fn sensor_time_halves(value: u128, name: &str) -> Result<(u64, u64), String> {
    replay_wire::split_sensor_time_end(value)
        .map_err(|_| format!("{name} exceeds the 2^64 exclusive sensor-time boundary"))
}

fn sensor_time_from_halves(high: u64, low: u64, name: &str) -> Result<u128, String> {
    replay_wire::join_sensor_time_end(high, low)
        .map_err(|_| format!("{name} exceeds the 2^64 exclusive sensor-time boundary"))
}

fn path_text<'a>(path: &'a std::path::Path, name: &str) -> Result<&'a str, String> {
    path.to_str()
        .ok_or_else(|| format!("{name} is not valid UTF-8"))
}

fn event_filter_kind(kind: ReplayFilterKind) -> EventFilterKind {
    match kind {
        ReplayFilterKind::TemporalRange => EventFilterKind::TemporalRange,
        ReplayFilterKind::SpatialRoi => EventFilterKind::SpatialRoi,
        ReplayFilterKind::Polarity => EventFilterKind::Polarity,
        ReplayFilterKind::PerPixelRefractory => EventFilterKind::PerPixelRefractory,
        ReplayFilterKind::SpatiotemporalNeighbor => EventFilterKind::SpatiotemporalNeighbor,
    }
}

fn replay_filter_kind(kind: EventFilterKind) -> ReplayFilterKind {
    match kind {
        EventFilterKind::TemporalRange => ReplayFilterKind::TemporalRange,
        EventFilterKind::SpatialRoi => ReplayFilterKind::SpatialRoi,
        EventFilterKind::Polarity => ReplayFilterKind::Polarity,
        EventFilterKind::PerPixelRefractory => ReplayFilterKind::PerPixelRefractory,
        EventFilterKind::SpatiotemporalNeighbor => ReplayFilterKind::SpatiotemporalNeighbor,
    }
}

fn to_wire_filter_kind(filter: &ReplayFilterSpec) -> wire::ReplayFilterKind {
    replay_wire::filter_kind_to_wire(event_filter_kind(filter.kind()))
}

fn validate_range(start_us: u64, end_us_exclusive: u128) -> Result<(), String> {
    SensorTimeRange::new(start_us, end_us_exclusive)
        .map(|_| ())
        .map_err(|error| format!("invalid replay sensor-time range: {error}"))
}

fn filter_fields(filter: &ReplayFilterSpec) -> Result<ReplayFilterFields, String> {
    match filter {
        ReplayFilterSpec::TemporalRange(value) => {
            validate_range(value.start_us, value.end_us_exclusive)?;
            sensor_time_halves(value.end_us_exclusive, "temporal range end")?;
            Ok(ReplayFilterFields::TemporalRange {
                start_us: value.start_us,
                end_us_exclusive: value.end_us_exclusive,
            })
        }
        ReplayFilterSpec::SpatialRoi(value) => {
            if value.x_min >= value.x_max_exclusive
                || value.y_min >= value.y_max_exclusive
                || value.x_max_exclusive > MAX_SENSOR_COORDINATE
                || value.y_max_exclusive > MAX_SENSOR_COORDINATE
            {
                return Err(
                    "replay spatial ROI must have positive area inside coordinate bounds".into(),
                );
            }
            Ok(ReplayFilterFields::SpatialRoi {
                x_min: value.x_min,
                y_min: value.y_min,
                x_max_exclusive: value.x_max_exclusive,
                y_max_exclusive: value.y_max_exclusive,
            })
        }
        ReplayFilterSpec::Polarity(value) => Ok(ReplayFilterFields::Polarity {
            include_on: value.include_on,
            include_off: value.include_off,
        }),
        ReplayFilterSpec::PerPixelRefractory(value) => {
            if value.refractory_us == 0 {
                return Err("replay refractory duration must be positive".into());
            }
            Ok(ReplayFilterFields::PerPixelRefractory {
                refractory_us: value.refractory_us,
            })
        }
        ReplayFilterSpec::SpatiotemporalNeighbor(value) => {
            if value.time_window_us == 0 || !(1..=MAX_NEIGHBOR_RADIUS).contains(&value.radius_px) {
                return Err("replay neighbor window or radius is outside bounds".into());
            }
            let neighbor_limit = (2 * u32::from(value.radius_px) + 1).pow(2) - 1;
            if value.min_neighbors == 0 || u32::from(value.min_neighbors) > neighbor_limit {
                return Err("replay neighbor count is outside its radius bound".into());
            }
            Ok(ReplayFilterFields::SpatiotemporalNeighbor {
                time_window_us: value.time_window_us,
                radius_px: value.radius_px,
                min_neighbors: value.min_neighbors,
            })
        }
    }
}

fn replay_filter_from_fields(fields: ReplayFilterFields) -> ReplayFilterSpec {
    match fields {
        ReplayFilterFields::TemporalRange {
            start_us,
            end_us_exclusive,
        } => ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
            start_us,
            end_us_exclusive,
        }),
        ReplayFilterFields::SpatialRoi {
            x_min,
            y_min,
            x_max_exclusive,
            y_max_exclusive,
        } => ReplayFilterSpec::SpatialRoi(SpatialROIFilter {
            x_min,
            y_min,
            x_max_exclusive,
            y_max_exclusive,
        }),
        ReplayFilterFields::Polarity {
            include_on,
            include_off,
        } => ReplayFilterSpec::Polarity(PolarityFilter {
            include_on,
            include_off,
        }),
        ReplayFilterFields::PerPixelRefractory { refractory_us } => {
            ReplayFilterSpec::PerPixelRefractory(PerPixelRefractoryFilter { refractory_us })
        }
        ReplayFilterFields::SpatiotemporalNeighbor {
            time_window_us,
            radius_px,
            min_neighbors,
        } => ReplayFilterSpec::SpatiotemporalNeighbor(SpatiotemporalNeighborFilter {
            time_window_us,
            radius_px,
            min_neighbors,
        }),
    }
}

fn filter_decode_error_message(error: ReplayFilterDecodeError) -> String {
    match error {
        ReplayFilterDecodeError::UnknownKind => "unknown replay filter kind".into(),
        ReplayFilterDecodeError::EndExceedsSensorBoundary => {
            "temporal range end exceeds the 2^64 exclusive sensor-time boundary".into()
        }
        ReplayFilterDecodeError::ChainTooLong => "replay filter chain exceeds five filters".into(),
    }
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
    String,
> {
    if chain.filters.len() > MAX_FILTER_COUNT {
        return Err("replay filter chain exceeds five filters".into());
    }
    let mut kinds = Vec::new();
    let mut fields = Vec::with_capacity(chain.filters.len());
    for filter in &chain.filters {
        let kind = to_wire_filter_kind(filter);
        if kinds.contains(&kind) {
            return Err("replay filter chain contains a duplicate filter kind".into());
        }
        kinds.push(kind);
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
) -> Result<ReplayFilterChain, String> {
    let fields =
        replay_wire::decode_replay_filter_chain(values).map_err(filter_decode_error_message)?;
    let filters = fields
        .into_iter()
        .map(replay_filter_from_fields)
        .collect::<Vec<_>>();
    let mut kinds = Vec::new();
    for filter in &filters {
        let kind = to_wire_filter_kind(filter);
        if kinds.contains(&kind) {
            return Err("replay filter chain contains a duplicate filter kind".into());
        }
        kinds.push(kind);
    }
    Ok(ReplayFilterChain { filters })
}

pub(crate) fn encode_request(request: &ReplayAnalysisRequest) -> Result<Vec<u8>, String> {
    encode_request_payload(request).map_err(|error| {
        format!(
            "replay generation {}, request {}: {error}",
            request.generation.0, request.request_id.0
        )
    })
}

fn encode_request_payload(request: &ReplayAnalysisRequest) -> Result<Vec<u8>, String> {
    if request.generation.0 == 0 || request.request_id.0 == 0 {
        return Err("replay generation and request ID must be nonzero".into());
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
            args.rate = validate_playback_rate(*rate)?;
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
                return Err("relocated replay source path does not match the request path".into());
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
}

pub(crate) fn encode_cancel(request: &ReplayExportCancelRequest) -> Result<Vec<u8>, String> {
    if request.generation.0 == 0 || request.export_request_id.0 == 0 {
        return Err(format!(
            "replay generation {}, request {}: replay cancel generation and request ID must be nonzero",
            request.generation.0, request.export_request_id.0
        ));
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
}

fn decode_snapshot(
    value: wire::ReplayAnalysisSnapshot<'_>,
) -> Result<ReplayAnalysisSnapshot, String> {
    let timeline_wire = value
        .timeline()
        .ok_or_else(|| "replay snapshot has no timeline".to_owned())?;
    let timeline = replay_wire::decode_replay_timeline(timeline_wire);
    let source_path = timeline
        .source_path
        .ok_or_else(|| "replay snapshot has no source path".to_owned())?;
    let sensor_time_range = SensorTimeBounds::new(timeline.start_us, timeline.end_us_inclusive)
        .map_err(|error| format!("invalid replay sensor-time bounds: {error}"))?;
    let geometry = SensorGeometry {
        width: timeline.width,
        height: timeline.height,
    }
    .validate()
    .map_err(|error| format!("invalid replay geometry: {error}"))?;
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
        .map_err(|error| format!("mismatched replay in and out points: {error}"))?;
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
        .map_err(|error| format!("invalid replay snapshot: {error}"))?;
    Ok(snapshot)
}

fn decode_filter_counts(value: wire::ReplayFilterCounts<'_>) -> Result<ReplayFilterCounts, String> {
    if value
        .stages()
        .is_some_and(|values| values.len() > MAX_FILTER_COUNT)
    {
        return Err("replay filter counts exceed five stages".into());
    }
    let fields = replay_wire::decode_replay_filter_counts(value).map_err(|error| match error {
        ReplayFilterDecodeError::UnknownKind => "unknown replay filter count kind".to_owned(),
        ReplayFilterDecodeError::EndExceedsSensorBoundary => {
            "temporal range end exceeds the 2^64 exclusive sensor-time boundary".to_owned()
        }
        ReplayFilterDecodeError::ChainTooLong => {
            "replay filter counts exceed five stages".to_owned()
        }
    })?;
    let counts = ReplayFilterCounts {
        input_count: fields.input_count,
        retained_count: fields.retained_count,
        rejected_count: fields.rejected_count,
        stages: fields
            .stages
            .into_iter()
            .map(|stage| ReplayFilterStageCounts {
                filter: replay_filter_kind(stage.kind),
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
        return Err("invalid replay filter count totals".into());
    }
    Ok(counts)
}

fn decode_receipt(value: wire::ClipExportReceipt<'_>) -> Result<ClipExportReceipt, String> {
    let fields = replay_wire::decode_replay_receipt(value).map_err(|error| match error {
        ReplayReceiptDecodeError::InputIdentity => "clip receipt has no input identity".to_owned(),
        ReplayReceiptDecodeError::InputPath => "clip receipt has no input path".to_owned(),
        ReplayReceiptDecodeError::OutputPath => "clip receipt has no output path".to_owned(),
    })?;
    let clip_type = match fields.clip_type {
        wire::ClipExportMode::OriginalEvents => ClipExportMode::OriginalEvents,
        wire::ClipExportMode::FilteredDerived => ClipExportMode::FilteredDerived,
        _ => return Err("unknown clip export mode".into()),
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
    let value = envelope
        .payload_as_replay_analysis_ready()
        .ok_or_else(|| "expected ReplayAnalysisReady payload".to_owned())?;
    decode_ready_payload(value)
        .map_err(|error| format!("replay generation {}: {error}", value.generation()))
}

fn decode_ready_payload(
    value: wire::ReplayAnalysisReady<'_>,
) -> Result<ReplayAnalysisReady, String> {
    let generation = value.generation();
    if generation == 0 {
        return Err("replay-ready generation must be nonzero".into());
    }
    let snapshot = decode_snapshot(
        value
            .snapshot()
            .ok_or_else(|| "replay-ready snapshot is missing".to_owned())?,
    )?;
    Ok(ReplayAnalysisReady {
        generation: ReplaySessionGeneration(generation),
        snapshot,
    })
}

pub(crate) fn decode_progress_envelope(
    envelope: &wire::Envelope<'_>,
) -> Result<ReplayAnalysisProgressEvent, String> {
    let value = envelope
        .payload_as_replay_analysis_progress_event()
        .ok_or_else(|| "expected ReplayAnalysisProgressEvent payload".to_owned())?;
    decode_progress_payload(value).map_err(|error| {
        format!(
            "replay generation {}, request {}: {error}",
            value.generation(),
            value.request_id()
        )
    })
}

fn decode_progress_payload(
    value: wire::ReplayAnalysisProgressEvent<'_>,
) -> Result<ReplayAnalysisProgressEvent, String> {
    let progress = value
        .progress()
        .ok_or_else(|| "replay export progress is missing".to_owned())?;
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
        return Err("invalid replay export progress".into());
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
    let value = envelope
        .payload_as_replay_analysis_result()
        .ok_or_else(|| "expected ReplayAnalysisResult payload".to_owned())?;
    decode_result_payload(value).map_err(|error| {
        format!(
            "replay generation {}, request {}: {error}",
            value.generation(),
            value.request_id()
        )
    })
}

fn decode_result_payload(
    value: wire::ReplayAnalysisResult<'_>,
) -> Result<ReplayAnalysisResult, String> {
    if value.generation() == 0 || value.request_id() == 0 {
        return Err("replay result generation and request ID must be nonzero".into());
    }
    let outcome = match value.outcome() {
        wire::ReplayAnalysisOutcomeKind::Applied => ReplayAnalysisOutcome::Applied {
            snapshot: decode_snapshot(
                value
                    .snapshot()
                    .ok_or_else(|| "applied replay result has no snapshot".to_owned())?,
            )?,
            temporal_state_reset: value.temporal_state_reset(),
        },
        wire::ReplayAnalysisOutcomeKind::Rejected => ReplayAnalysisOutcome::Rejected(
            value.message().unwrap_or("request rejected").to_owned(),
        ),
        wire::ReplayAnalysisOutcomeKind::Exported => {
            ReplayAnalysisOutcome::Exported(decode_receipt(
                value
                    .receipt()
                    .ok_or_else(|| "exported replay result has no receipt".to_owned())?,
            )?)
        }
        wire::ReplayAnalysisOutcomeKind::ExportFailed => ReplayAnalysisOutcome::ExportFailed(
            value.message().unwrap_or("clip export failed").to_owned(),
        ),
        wire::ReplayAnalysisOutcomeKind::ExportCancelled => ReplayAnalysisOutcome::ExportCancelled(
            value
                .message()
                .unwrap_or("clip export cancelled")
                .to_owned(),
        ),
        _ => return Err("unknown replay-analysis outcome".into()),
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

    #[test]
    fn relocate_source_encodes_the_new_path() {
        let path = PathBuf::from("/recordings/renamed.mcap");
        let request = ReplayAnalysisRequest {
            generation: ReplaySessionGeneration(3),
            request_id: ReplayRequestId(1),
            input_path: path.clone(),
            operation: ReplayOperation::RelocateSource { path: path.clone() },
        };
        let bytes = encode_request(&request).unwrap();
        let envelope = capture_protocol_core::decode_envelope(&bytes).unwrap();
        let decoded = envelope
            .payload_as_replay_analysis_request()
            .expect("relocation request payload");
        assert_eq!(
            decoded.operation(),
            wire::ReplayOperationKind::RelocateSource
        );
        assert_eq!(
            decoded.input_path(),
            Some(path.to_str().expect("path text"))
        );
    }

    #[test]
    fn filter_chain_encodes_all_stages_and_rejects_duplicates() {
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
        let bytes = encode_request(&request).expect("filter request");
        let envelope = capture_protocol_core::decode_envelope(&bytes).expect("envelope");
        let decoded = envelope
            .payload_as_replay_analysis_request()
            .expect("request payload");
        assert_eq!(decoded.operation(), wire::ReplayOperationKind::SetFilters);
        let stages =
            replay_wire::decode_replay_filter_chain(decoded.filters()).expect("encoded filters");
        assert_eq!(stages.len(), 5);
        assert_eq!(stages[0], filter_fields(&filters.filters[0]).unwrap());
        assert_eq!(stages[4], filter_fields(&filters.filters[4]).unwrap());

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
        let error = encode_request(&duplicate).expect_err("duplicate filter kind");
        assert!(error.contains("duplicate filter kind"));
    }

    #[test]
    fn mismatched_in_and_out_points_are_rejected_at_decode() {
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
        .expect("ready packet");
        let envelope = capture_protocol_core::decode_envelope(&bytes).expect("envelope");
        let error = decode_ready_envelope(&envelope).expect_err("mismatched points");
        assert!(error.contains("mismatched replay in and out points"));
    }
}
