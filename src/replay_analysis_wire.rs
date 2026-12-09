use std::path::PathBuf;

use crate::{
    capture_protocol::{self, wire},
    replay_analysis_ui::{
        ClipExportMode, ClipExportProgress, ClipExportReceipt, ClipInputIdentity, MAX_FILTER_COUNT,
        MAX_NEIGHBOR_RADIUS, MAX_SENSOR_COORDINATE, PerPixelRefractoryFilter, PlaybackSelection,
        PolarityFilter, ReplayAnalysisOutcome, ReplayAnalysisProgressEvent, ReplayAnalysisReady,
        ReplayAnalysisRequest, ReplayAnalysisResult, ReplayAnalysisSnapshot,
        ReplayExportCancelRequest, ReplayFilterChain, ReplayFilterCounts, ReplayFilterKind,
        ReplayFilterSpec, ReplayFilterStageCounts, ReplaySessionGeneration,
        ReplayTimelineDescriptor, SensorGeometry, SensorTimeBounds, SensorTimeRange,
        SpatialROIFilter, SpatiotemporalNeighborFilter, TemporalRangeFilter,
    },
};

const SENSOR_TIME_END_EXCLUSIVE_MAX: u128 = 1_u128 << 64;

fn u128_halves(value: u128, name: &str) -> Result<(u64, u64), String> {
    if value > SENSOR_TIME_END_EXCLUSIVE_MAX {
        return Err(format!(
            "{name} exceeds the 2^64 exclusive sensor-time boundary"
        ));
    }
    Ok(((value >> 64) as u64, value as u64))
}

fn from_u128_halves(high: u64, low: u64, name: &str) -> Result<u128, String> {
    if high > 1 || (high == 1 && low != 0) {
        return Err(format!(
            "{name} exceeds the 2^64 exclusive sensor-time boundary"
        ));
    }
    Ok((u128::from(high) << 64) | u128::from(low))
}

fn path_text<'a>(path: &'a std::path::Path, name: &str) -> Result<&'a str, String> {
    path.to_str()
        .ok_or_else(|| format!("{name} is not valid UTF-8"))
}

fn to_wire_filter_kind(filter: &ReplayFilterSpec) -> wire::ReplayFilterKind {
    match filter {
        ReplayFilterSpec::TemporalRange(_) => wire::ReplayFilterKind::TemporalRange,
        ReplayFilterSpec::SpatialRoi(_) => wire::ReplayFilterKind::SpatialRoi,
        ReplayFilterSpec::Polarity(_) => wire::ReplayFilterKind::Polarity,
        ReplayFilterSpec::PerPixelRefractory(_) => wire::ReplayFilterKind::PerPixelRefractory,
        ReplayFilterSpec::SpatiotemporalNeighbor(_) => {
            wire::ReplayFilterKind::SpatiotemporalNeighbor
        }
    }
}

fn encode_filter<'a>(
    builder: &mut flatbuffers::FlatBufferBuilder<'a>,
    filter: &ReplayFilterSpec,
) -> Result<flatbuffers::WIPOffset<wire::ReplayFilterSpec<'a>>, String> {
    let mut args = wire::ReplayFilterSpecArgs {
        kind: to_wire_filter_kind(filter),
        ..Default::default()
    };
    match filter {
        ReplayFilterSpec::TemporalRange(value) => {
            validate_range(value.start_us, value.end_us_exclusive)?;
            let (high, low) = u128_halves(value.end_us_exclusive, "temporal range end")?;
            args.start_us = value.start_us;
            args.end_us_exclusive_hi = high;
            args.end_us_exclusive_lo = low;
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
            args.x_min = value.x_min;
            args.y_min = value.y_min;
            args.x_max_exclusive = value.x_max_exclusive;
            args.y_max_exclusive = value.y_max_exclusive;
        }
        ReplayFilterSpec::Polarity(value) => {
            args.include_on = value.include_on;
            args.include_off = value.include_off;
        }
        ReplayFilterSpec::PerPixelRefractory(value) => {
            if value.refractory_us == 0 {
                return Err("replay refractory duration must be positive".into());
            }
            args.refractory_us = value.refractory_us;
        }
        ReplayFilterSpec::SpatiotemporalNeighbor(value) => {
            if value.time_window_us == 0 || !(1..=MAX_NEIGHBOR_RADIUS).contains(&value.radius_px) {
                return Err("replay neighbor window or radius is outside bounds".into());
            }
            let neighbor_limit = (2 * u32::from(value.radius_px) + 1).pow(2) - 1;
            if value.min_neighbors == 0 || u32::from(value.min_neighbors) > neighbor_limit {
                return Err("replay neighbor count is outside its radius bound".into());
            }
            args.time_window_us = value.time_window_us;
            args.radius_px = value.radius_px;
            args.min_neighbors = value.min_neighbors;
        }
    }
    Ok(wire::ReplayFilterSpec::create(builder, &args))
}

fn decode_filter(value: wire::ReplayFilterSpec<'_>) -> Result<ReplayFilterSpec, String> {
    match value.kind() {
        wire::ReplayFilterKind::TemporalRange => {
            Ok(ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
                start_us: value.start_us(),
                end_us_exclusive: from_u128_halves(
                    value.end_us_exclusive_hi(),
                    value.end_us_exclusive_lo(),
                    "temporal range end",
                )?,
            }))
        }
        wire::ReplayFilterKind::SpatialRoi => Ok(ReplayFilterSpec::SpatialRoi(SpatialROIFilter {
            x_min: value.x_min(),
            y_min: value.y_min(),
            x_max_exclusive: value.x_max_exclusive(),
            y_max_exclusive: value.y_max_exclusive(),
        })),
        wire::ReplayFilterKind::Polarity => Ok(ReplayFilterSpec::Polarity(PolarityFilter {
            include_on: value.include_on(),
            include_off: value.include_off(),
        })),
        wire::ReplayFilterKind::PerPixelRefractory => Ok(ReplayFilterSpec::PerPixelRefractory(
            PerPixelRefractoryFilter {
                refractory_us: value.refractory_us(),
            },
        )),
        wire::ReplayFilterKind::SpatiotemporalNeighbor => Ok(
            ReplayFilterSpec::SpatiotemporalNeighbor(SpatiotemporalNeighborFilter {
                time_window_us: value.time_window_us(),
                radius_px: value.radius_px(),
                min_neighbors: value.min_neighbors(),
            }),
        ),
        _ => Err("unknown replay filter kind".into()),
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
    if chain.filters.len() > 5 {
        return Err("replay filter chain exceeds five filters".into());
    }
    let mut kinds = Vec::new();
    let mut offsets = Vec::with_capacity(chain.filters.len());
    for filter in &chain.filters {
        let kind = to_wire_filter_kind(filter);
        if kinds.contains(&kind) {
            return Err("replay filter chain contains a duplicate filter kind".into());
        }
        kinds.push(kind);
        offsets.push(encode_filter(builder, filter)?);
    }
    if offsets.is_empty() {
        Ok(None)
    } else {
        Ok(Some(builder.create_vector(&offsets)))
    }
}

fn decode_filter_chain(
    values: Option<
        flatbuffers::Vector<'_, flatbuffers::ForwardsUOffset<wire::ReplayFilterSpec<'_>>>,
    >,
) -> Result<ReplayFilterChain, String> {
    let mut filters = Vec::new();
    if let Some(values) = values {
        if values.len() > 5 {
            return Err("replay filter chain exceeds five filters".into());
        }
        for value in values.iter() {
            filters.push(decode_filter(value)?);
        }
    }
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

fn validate_range(start_us: u64, end_us_exclusive: u128) -> Result<(), String> {
    SensorTimeRange::new(start_us, end_us_exclusive)
        .map(|_| ())
        .map_err(|error| format!("invalid replay sensor-time range: {error}"))
}

fn encode_request_payload(request: &ReplayAnalysisRequest) -> Result<Vec<u8>, String> {
    if request.generation.0 == 0 || request.request_id.0 == 0 {
        return Err("replay generation and request ID must be nonzero".into());
    }
    let mut builder = flatbuffers::FlatBufferBuilder::new();
    let input_path = builder.create_string(path_text(&request.input_path, "replay input path")?);
    let operation;
    let mut playing = false;
    let mut sensor_time_us = 0;
    let mut from_sensor_time_us = 0;
    let mut to_sensor_time_us = 0;
    let mut range_start_us = 0;
    let mut range_end_us_exclusive = 0u128;
    let mut preserve_original_events = false;
    let mut reset_temporal_state = false;
    let mut bypassed = false;
    let mut filters = ReplayFilterChain::empty();
    let mut clip_mode = wire::ClipExportMode::OriginalEvents;
    let mut output_path = None;
    let mut source_generation = 0;
    let mut rate = crate::replay_analysis_ui::DEFAULT_PLAYBACK_RATE;
    match &request.operation {
        crate::replay_analysis_ui::ReplayOperation::SetPlayback { playing: value } => {
            operation = wire::ReplayOperationKind::SetPlayback;
            playing = *value;
        }
        crate::replay_analysis_ui::ReplayOperation::SetRate { rate: value } => {
            operation = wire::ReplayOperationKind::SetRate;
            rate = crate::replay_analysis_ui::validate_playback_rate(*value)?;
        }
        crate::replay_analysis_ui::ReplayOperation::Seek {
            sensor_time_us: value,
            reset_temporal_state: reset,
        } => {
            operation = wire::ReplayOperationKind::Seek;
            sensor_time_us = *value;
            reset_temporal_state = *reset;
        }
        crate::replay_analysis_ui::ReplayOperation::StepBackward {
            from_sensor_time_us: from,
            to_sensor_time_us: to,
            reset_temporal_state: reset,
        } => {
            operation = wire::ReplayOperationKind::StepBackward;
            from_sensor_time_us = *from;
            to_sensor_time_us = *to;
            reset_temporal_state = *reset;
        }
        crate::replay_analysis_ui::ReplayOperation::StepForward {
            from_sensor_time_us: from,
            to_sensor_time_us: to,
            reset_temporal_state: reset,
        } => {
            operation = wire::ReplayOperationKind::StepForward;
            from_sensor_time_us = *from;
            to_sensor_time_us = *to;
            reset_temporal_state = *reset;
        }
        crate::replay_analysis_ui::ReplayOperation::SetInPoint {
            sensor_time_us: value,
        } => {
            operation = wire::ReplayOperationKind::SetInPoint;
            sensor_time_us = *value;
        }
        crate::replay_analysis_ui::ReplayOperation::SetOutPoint { end_us_exclusive } => {
            operation = wire::ReplayOperationKind::SetOutPoint;
            range_end_us_exclusive = *end_us_exclusive;
        }
        crate::replay_analysis_ui::ReplayOperation::SetRange { range } => {
            validate_range(range.start_us, range.end_us_exclusive)?;
            operation = wire::ReplayOperationKind::SetRange;
            range_start_us = range.start_us;
            range_end_us_exclusive = range.end_us_exclusive;
        }
        crate::replay_analysis_ui::ReplayOperation::SelectRange { range } => {
            validate_range(range.start_us, range.end_us_exclusive)?;
            operation = wire::ReplayOperationKind::SelectRange;
            range_start_us = range.start_us;
            range_end_us_exclusive = range.end_us_exclusive;
        }
        crate::replay_analysis_ui::ReplayOperation::SetPlaybackLoop { enabled } => {
            operation = wire::ReplayOperationKind::SetPlaybackLoop;
            playing = *enabled;
        }
        crate::replay_analysis_ui::ReplayOperation::SetFilters {
            filters: value,
            preserve_original_events: preserve,
            reset_temporal_state: reset,
        } => {
            operation = wire::ReplayOperationKind::SetFilters;
            filters = value.clone();
            preserve_original_events = *preserve;
            reset_temporal_state = *reset;
        }
        crate::replay_analysis_ui::ReplayOperation::SetBypass {
            bypassed: value,
            preserve_original_events: preserve,
            reset_temporal_state: reset,
        } => {
            operation = wire::ReplayOperationKind::SetBypass;
            bypassed = *value;
            preserve_original_events = *preserve;
            reset_temporal_state = *reset;
        }
        crate::replay_analysis_ui::ReplayOperation::ResetFilters {
            preserve_original_events: preserve,
            reset_temporal_state: reset,
        } => {
            operation = wire::ReplayOperationKind::ResetFilters;
            preserve_original_events = *preserve;
            reset_temporal_state = *reset;
        }
        crate::replay_analysis_ui::ReplayOperation::ExportClip {
            range,
            mode,
            filter_specs,
            output_path: path,
            source_generation: source,
        } => {
            operation = wire::ReplayOperationKind::ExportClip;
            validate_range(range.start_us, range.end_us_exclusive)?;
            range_start_us = range.start_us;
            range_end_us_exclusive = range.end_us_exclusive;
            filters = filter_specs.clone();
            clip_mode = match mode {
                ClipExportMode::OriginalEvents => wire::ClipExportMode::OriginalEvents,
                ClipExportMode::FilteredDerived => wire::ClipExportMode::FilteredDerived,
            };
            output_path = Some(builder.create_string(path_text(path, "clip output path")?));
            source_generation = source.0;
        }
        crate::replay_analysis_ui::ReplayOperation::RelocateSource { path } => {
            if *path != request.input_path {
                return Err("relocated replay source path does not match the request path".into());
            }
            operation = wire::ReplayOperationKind::RelocateSource;
        }
    }
    let (range_end_us_exclusive_hi, range_end_us_exclusive_lo) =
        u128_halves(range_end_us_exclusive, "request range end")?;
    let filters = encode_filter_chain(&mut builder, &filters)?;
    let request_offset = wire::ReplayAnalysisRequest::create(
        &mut builder,
        &wire::ReplayAnalysisRequestArgs {
            generation: request.generation.0,
            request_id: request.request_id.0,
            input_path: Some(input_path),
            operation,
            playing,
            sensor_time_us,
            from_sensor_time_us,
            to_sensor_time_us,
            range_start_us,
            range_end_us_exclusive_hi,
            range_end_us_exclusive_lo,
            preserve_original_events,
            reset_temporal_state,
            bypassed,
            filters,
            clip_mode,
            output_path,
            source_generation,
            rate,
        },
    );
    finish_packet(
        &mut builder,
        wire::Payload::ReplayAnalysisRequest,
        request_offset.as_union_value(),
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
    finish_packet(
        &mut builder,
        wire::Payload::ReplayExportCancelRequest,
        payload.as_union_value(),
    )
}

fn finish_packet(
    builder: &mut flatbuffers::FlatBufferBuilder<'_>,
    payload_type: wire::Payload,
    payload: flatbuffers::WIPOffset<flatbuffers::UnionWIPOffset>,
) -> Result<Vec<u8>, String> {
    capture_protocol::encode_packet_bounded(builder, payload_type, payload)
        .map_err(|error| format!("replay-analysis packet rejected: {error}"))
}

fn decode_snapshot(
    value: wire::ReplayAnalysisSnapshot<'_>,
) -> Result<ReplayAnalysisSnapshot, String> {
    let timeline = value
        .timeline()
        .ok_or_else(|| "replay snapshot has no timeline".to_owned())?;
    let source_path = timeline
        .source_path()
        .ok_or_else(|| "replay snapshot has no source path".to_owned())?;
    let sensor_time_range = SensorTimeBounds::new(timeline.start_us(), timeline.end_us_inclusive())
        .map_err(|error| format!("invalid replay sensor-time bounds: {error}"))?;
    let geometry = SensorGeometry {
        width: timeline.width(),
        height: timeline.height(),
    }
    .validate()
    .map_err(|error| format!("invalid replay geometry: {error}"))?;
    let out_point = if timeline.has_out_point() {
        Some(from_u128_halves(
            timeline.out_point_us_exclusive_hi(),
            timeline.out_point_us_exclusive_lo(),
            "out point",
        )?)
    } else {
        None
    };
    let playback = PlaybackSelection::from_endpoints(
        timeline.has_in_point().then_some(timeline.in_point_us()),
        out_point,
    )
    .map_err(|error| format!("mismatched replay in and out points: {error}"))?;
    let snapshot = ReplayAnalysisSnapshot {
        timeline: ReplayTimelineDescriptor {
            source_path: PathBuf::from(source_path),
            sensor_time_range,
            cursor_us: timeline.cursor_us(),
            playing: timeline.playing(),
            playback_loop: timeline.playback_loop(),
            playback,
            previous_step_target_us: timeline
                .has_previous_step_target()
                .then_some(timeline.previous_step_target_us()),
            next_step_target_us: timeline
                .has_next_step_target()
                .then_some(timeline.next_step_target_us()),
            geometry,
            rate: timeline.rate(),
            activity_on: timeline
                .activity_on()
                .map(|values| values.iter().collect())
                .unwrap_or_default(),
            activity_off: timeline
                .activity_off()
                .map(|values| values.iter().collect())
                .unwrap_or_default(),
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
    let mut stages = Vec::new();
    if let Some(values) = value.stages() {
        if values.len() > MAX_FILTER_COUNT {
            return Err("replay filter counts exceed five stages".into());
        }
        for stage in values.iter() {
            let filter = match stage.kind() {
                wire::ReplayFilterKind::TemporalRange => ReplayFilterKind::TemporalRange,
                wire::ReplayFilterKind::SpatialRoi => ReplayFilterKind::SpatialRoi,
                wire::ReplayFilterKind::Polarity => ReplayFilterKind::Polarity,
                wire::ReplayFilterKind::PerPixelRefractory => ReplayFilterKind::PerPixelRefractory,
                wire::ReplayFilterKind::SpatiotemporalNeighbor => {
                    ReplayFilterKind::SpatiotemporalNeighbor
                }
                _ => return Err("unknown replay filter count kind".into()),
            };
            stages.push(ReplayFilterStageCounts {
                filter,
                input_count: stage.input_count(),
                retained_count: stage.retained_count(),
                rejected_count: stage.rejected_count(),
            });
        }
    }
    let counts = ReplayFilterCounts {
        input_count: value.input_count(),
        retained_count: value.retained_count(),
        rejected_count: value.rejected_count(),
        stages,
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
    let identity = value
        .input_identity()
        .ok_or_else(|| "clip receipt has no input identity".to_owned())?;
    let input_path = identity
        .path()
        .ok_or_else(|| "clip receipt has no input path".to_owned())?;
    let output_path = value
        .output_path()
        .ok_or_else(|| "clip receipt has no output path".to_owned())?;
    let clip_type = match value.clip_type() {
        wire::ClipExportMode::OriginalEvents => ClipExportMode::OriginalEvents,
        wire::ClipExportMode::FilteredDerived => ClipExportMode::FilteredDerived,
        _ => return Err("unknown clip export mode".into()),
    };
    let end_sensor_time_us_exclusive = from_u128_halves(
        value.end_sensor_time_us_exclusive_hi(),
        value.end_sensor_time_us_exclusive_lo(),
        "clip end",
    )?;
    validate_range(value.start_sensor_time_us(), end_sensor_time_us_exclusive)?;
    Ok(ClipExportReceipt {
        input_identity: ClipInputIdentity {
            path: PathBuf::from(input_path),
            device: identity.device(),
            inode: identity.inode(),
            size_bytes: identity.size_bytes(),
            modified_ns: identity.modified_ns(),
            capture_id: identity.capture_id().map(str::to_owned),
        },
        output_path: PathBuf::from(output_path),
        start_sensor_time_us: value.start_sensor_time_us(),
        end_sensor_time_us_exclusive,
        clip_type,
        events_written: value.events_written(),
        triggers_written: value.triggers_written(),
        decoded_sensor_bytes: value.decoded_sensor_bytes(),
        output_payload_bytes: value.output_payload_bytes(),
        output_file_bytes: value.output_file_bytes(),
        applied_filters_json: value.applied_filters_json().unwrap_or_default().to_owned(),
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
    let progress = ClipExportProgress {
        input_events: progress.input_events(),
        input_triggers: progress.input_triggers(),
        selected_events: progress.selected_events(),
        selected_triggers: progress.selected_triggers(),
        decoded_sensor_bytes: progress.decoded_sensor_bytes(),
        output_payload_bytes: progress.output_payload_bytes(),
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
        request_id: crate::replay_analysis_ui::ReplayRequestId(value.request_id()),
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
        request_id: crate::replay_analysis_ui::ReplayRequestId(value.request_id()),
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
            generation: crate::replay_analysis_ui::ReplaySessionGeneration(3),
            request_id: crate::replay_analysis_ui::ReplayRequestId(1),
            input_path: path.clone(),
            operation: crate::replay_analysis_ui::ReplayOperation::RelocateSource {
                path: path.clone(),
            },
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
        let bytes = capture_protocol::encode_packet_bounded(
            &mut builder,
            wire::Payload::ReplayAnalysisReady,
            ready.as_union_value(),
        )
        .expect("ready packet");
        let envelope = capture_protocol_core::decode_envelope(&bytes).expect("envelope");
        let error = decode_ready_envelope(&envelope).expect_err("mismatched points");
        assert!(error.contains("mismatched replay in and out points"));
    }
}
