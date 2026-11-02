use std::path::PathBuf;

use crate::{
    capture_protocol::{self, wire},
    replay_analysis_ui::{
        ClipExportMode, ClipExportProgress, ClipExportReceipt, ClipInputIdentity,
        PerPixelRefractoryFilter, PolarityFilter, ReplayAnalysisOutcome,
        ReplayAnalysisProgressEvent, ReplayAnalysisReady, ReplayAnalysisRequest,
        ReplayAnalysisResult, ReplayAnalysisSnapshot, ReplayExportCancelRequest, ReplayFilterChain,
        ReplayFilterCounts, ReplayFilterKind, ReplayFilterSpec, ReplayFilterStageCounts,
        ReplaySessionGeneration, ReplayTimelineDescriptor, SensorGeometry, SensorTimeBounds,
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
            let (high, low) = u128_halves(value.end_us_exclusive, "temporal range end")?;
            args.start_us = value.start_us;
            args.end_us_exclusive_hi = high;
            args.end_us_exclusive_lo = low;
        }
        ReplayFilterSpec::SpatialRoi(value) => {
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
            args.refractory_us = value.refractory_us;
        }
        ReplayFilterSpec::SpatiotemporalNeighbor(value) => {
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
    match &request.operation {
        crate::replay_analysis_ui::ReplayOperation::SetPlayback { playing: value } => {
            operation = wire::ReplayOperationKind::SetPlayback;
            playing = *value;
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
            operation = wire::ReplayOperationKind::SetRange;
            range_start_us = range.start_us;
            range_end_us_exclusive = range.end_us_exclusive;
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
        },
    );
    finish_packet(
        &mut builder,
        wire::Payload::ReplayAnalysisRequest,
        request_offset,
    )
}

pub(crate) fn encode_cancel(request: &ReplayExportCancelRequest) -> Result<Vec<u8>, String> {
    if request.generation.0 == 0 || request.export_request_id.0 == 0 {
        return Err("replay cancel generation and request ID must be nonzero".into());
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
        payload,
    )
}

fn finish_packet<'a, T: flatbuffers::Follow<'a> + 'a>(
    builder: &mut flatbuffers::FlatBufferBuilder<'a>,
    payload_type: wire::Payload,
    payload: flatbuffers::WIPOffset<T>,
) -> Result<Vec<u8>, String> {
    let envelope = wire::Envelope::create(
        builder,
        &wire::EnvelopeArgs {
            version: 1,
            payload_type,
            payload: Some(payload.as_union_value()),
        },
    );
    builder.finish_size_prefixed(envelope, Some("PCAP"));
    let bytes = builder.finished_data().to_vec();
    if bytes.len() > capture_protocol::MAX_ENVELOPE_BYTES + 4 {
        return Err("replay-analysis packet exceeds the 4 MiB protocol limit".into());
    }
    Ok(bytes)
}

fn decode_envelope(bytes: &[u8]) -> Result<wire::Envelope<'_>, String> {
    if bytes.len() < 12 || bytes.len() > capture_protocol::MAX_ENVELOPE_BYTES + 4 {
        return Err("replay-analysis packet length is outside protocol bounds".into());
    }
    let declared = u32::from_le_bytes(
        bytes[..4]
            .try_into()
            .map_err(|_| "truncated packet length")?,
    ) as usize;
    if declared != bytes.len() - 4 {
        return Err("replay-analysis packet length mismatch".into());
    }
    if !flatbuffers::buffer_has_identifier(bytes, "PCAP", true) {
        return Err("invalid PCAP file identifier".into());
    }
    let envelope = wire::size_prefixed_root_as_envelope_with_opts(
        &flatbuffers::VerifierOptions::default(),
        bytes,
    )
    .map_err(|error| error.to_string())?;
    if envelope.version() != 1 {
        return Err("unsupported replay-analysis protocol version".into());
    }
    Ok(envelope)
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
    let snapshot = ReplayAnalysisSnapshot {
        timeline: ReplayTimelineDescriptor {
            source_path: PathBuf::from(source_path),
            sensor_time_range,
            cursor_us: timeline.cursor_us(),
            playing: timeline.playing(),
            in_point_us: timeline.has_in_point().then_some(timeline.in_point_us()),
            out_point_us_exclusive: out_point,
            previous_step_target_us: timeline
                .has_previous_step_target()
                .then_some(timeline.previous_step_target_us()),
            next_step_target_us: timeline
                .has_next_step_target()
                .then_some(timeline.next_step_target_us()),
            geometry,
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
    Ok(ClipExportReceipt {
        input_identity: ClipInputIdentity {
            path: PathBuf::from(input_path),
            device: identity.device(),
            inode: identity.inode(),
            size_bytes: identity.size_bytes(),
            modified_ns: identity.modified_ns(),
            capture_id: identity.capture_id().unwrap_or_default().to_owned(),
        },
        output_path: PathBuf::from(output_path),
        start_sensor_time_us: value.start_sensor_time_us(),
        end_sensor_time_us_exclusive: from_u128_halves(
            value.end_sensor_time_us_exclusive_hi(),
            value.end_sensor_time_us_exclusive_lo(),
            "clip end",
        )?,
        clip_type,
        events_written: value.events_written(),
        triggers_written: value.triggers_written(),
        decoded_sensor_bytes: value.decoded_sensor_bytes(),
        output_payload_bytes: value.output_payload_bytes(),
        output_file_bytes: value.output_file_bytes(),
        applied_filters_json: value.applied_filters_json().unwrap_or_default().to_owned(),
    })
}

pub(crate) fn decode_ready(bytes: &[u8]) -> Result<ReplayAnalysisReady, String> {
    let envelope = decode_envelope(bytes)?;
    let value = envelope
        .payload_as_replay_analysis_ready()
        .ok_or_else(|| "expected ReplayAnalysisReady payload".to_owned())?;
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

pub(crate) fn decode_progress(bytes: &[u8]) -> Result<ReplayAnalysisProgressEvent, String> {
    let envelope = decode_envelope(bytes)?;
    let value = envelope
        .payload_as_replay_analysis_progress_event()
        .ok_or_else(|| "expected ReplayAnalysisProgressEvent payload".to_owned())?;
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

pub(crate) fn decode_result(bytes: &[u8]) -> Result<ReplayAnalysisResult, String> {
    let envelope = decode_envelope(bytes)?;
    let value = envelope
        .payload_as_replay_analysis_result()
        .ok_or_else(|| "expected ReplayAnalysisResult payload".to_owned())?;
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
