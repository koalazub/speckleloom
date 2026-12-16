use capture_protocol_core::{ProtocolError, wire};
use event_filters::{FilterKind, MAX_FILTER_COUNT};
use flatbuffers::{FlatBufferBuilder, WIPOffset};

const SENSOR_TIME_END_EXCLUSIVE_MAX: u128 = 1_u128 << 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SensorTimeBoundaryError {
    ExceedsExclusiveMaximum,
}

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

pub(crate) fn wrap_extension<T>(
    payload_type: wire::Payload,
    result: Result<T, String>,
) -> Result<T, ProtocolError> {
    result.map_err(|message| ProtocolError::Extension {
        payload_type,
        message,
    })
}

pub(crate) fn encode_replay_packet(
    builder: &mut FlatBufferBuilder<'_>,
    payload_type: wire::Payload,
    payload: WIPOffset<flatbuffers::UnionWIPOffset>,
    rejection_context: &str,
) -> Result<Vec<u8>, String> {
    capture_protocol_core::encode_packet_bounded(builder, payload_type, payload)
        .map_err(|error| format!("{rejection_context}: {error}"))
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

fn filter_kind_from_wire(kind: wire::ReplayFilterKind) -> Option<FilterKind> {
    match kind {
        wire::ReplayFilterKind::TemporalRange => Some(FilterKind::TemporalRange),
        wire::ReplayFilterKind::SpatialRoi => Some(FilterKind::SpatialRoi),
        wire::ReplayFilterKind::Polarity => Some(FilterKind::Polarity),
        wire::ReplayFilterKind::PerPixelRefractory => Some(FilterKind::PerPixelRefractory),
        wire::ReplayFilterKind::SpatiotemporalNeighbor => Some(FilterKind::SpatiotemporalNeighbor),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplayFilterFields {
    TemporalRange {
        start_us: u64,
        end_us_exclusive: u128,
    },
    SpatialRoi {
        x_min: u32,
        y_min: u32,
        x_max_exclusive: u32,
        y_max_exclusive: u32,
    },
    Polarity {
        include_on: bool,
        include_off: bool,
    },
    PerPixelRefractory {
        refractory_us: u64,
    },
    SpatiotemporalNeighbor {
        time_window_us: u64,
        radius_px: u8,
        min_neighbors: u16,
    },
}

impl ReplayFilterFields {
    fn kind(self) -> FilterKind {
        match self {
            Self::TemporalRange { .. } => FilterKind::TemporalRange,
            Self::SpatialRoi { .. } => FilterKind::SpatialRoi,
            Self::Polarity { .. } => FilterKind::Polarity,
            Self::PerPixelRefractory { .. } => FilterKind::PerPixelRefractory,
            Self::SpatiotemporalNeighbor { .. } => FilterKind::SpatiotemporalNeighbor,
        }
    }

    pub(crate) fn encode<'a>(
        self,
        builder: &mut FlatBufferBuilder<'a>,
    ) -> WIPOffset<wire::ReplayFilterSpec<'a>> {
        let mut args = wire::ReplayFilterSpecArgs {
            kind: filter_kind_to_wire(self.kind()),
            ..Default::default()
        };
        match self {
            Self::TemporalRange {
                start_us,
                end_us_exclusive,
            } => {
                args.start_us = start_us;
                args.end_us_exclusive_hi = (end_us_exclusive >> 64) as u64;
                args.end_us_exclusive_lo = end_us_exclusive as u64;
            }
            Self::SpatialRoi {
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
            Self::Polarity {
                include_on,
                include_off,
            } => {
                args.include_on = include_on;
                args.include_off = include_off;
            }
            Self::PerPixelRefractory { refractory_us } => {
                args.refractory_us = refractory_us;
            }
            Self::SpatiotemporalNeighbor {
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplayFilterDecodeError {
    UnknownKind,
    EndExceedsSensorBoundary,
    ChainTooLong,
}

pub(crate) fn decode_replay_filter(
    value: wire::ReplayFilterSpec<'_>,
) -> Result<ReplayFilterFields, ReplayFilterDecodeError> {
    let kind = filter_kind_from_wire(value.kind()).ok_or(ReplayFilterDecodeError::UnknownKind)?;
    match kind {
        FilterKind::TemporalRange => {
            let end_us_exclusive =
                join_sensor_time_end(value.end_us_exclusive_hi(), value.end_us_exclusive_lo())
                    .map_err(|_| ReplayFilterDecodeError::EndExceedsSensorBoundary)?;
            Ok(ReplayFilterFields::TemporalRange {
                start_us: value.start_us(),
                end_us_exclusive,
            })
        }
        FilterKind::SpatialRoi => Ok(ReplayFilterFields::SpatialRoi {
            x_min: value.x_min(),
            y_min: value.y_min(),
            x_max_exclusive: value.x_max_exclusive(),
            y_max_exclusive: value.y_max_exclusive(),
        }),
        FilterKind::Polarity => Ok(ReplayFilterFields::Polarity {
            include_on: value.include_on(),
            include_off: value.include_off(),
        }),
        FilterKind::PerPixelRefractory => Ok(ReplayFilterFields::PerPixelRefractory {
            refractory_us: value.refractory_us(),
        }),
        FilterKind::SpatiotemporalNeighbor => Ok(ReplayFilterFields::SpatiotemporalNeighbor {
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
) -> Result<Vec<ReplayFilterFields>, ReplayFilterDecodeError> {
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
    filters: &[ReplayFilterFields],
) -> WIPOffset<flatbuffers::Vector<'a, flatbuffers::ForwardsUOffset<wire::ReplayFilterSpec<'a>>>> {
    let offsets = filters
        .iter()
        .map(|filter| filter.encode(builder))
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
            let kind =
                filter_kind_from_wire(stage.kind()).ok_or(ReplayFilterDecodeError::UnknownKind)?;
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
        activity_on: timeline
            .activity_on()
            .map(|values| values.iter().collect())
            .unwrap_or_default(),
        activity_off: timeline
            .activity_off()
            .map(|values| values.iter().collect())
            .unwrap_or_default(),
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
    pub clip_type: wire::ClipExportMode,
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
        clip_type: value.clip_type(),
        events_written: value.events_written(),
        triggers_written: value.triggers_written(),
        decoded_sensor_bytes: value.decoded_sensor_bytes(),
        output_payload_bytes: value.output_payload_bytes(),
        output_file_bytes: value.output_file_bytes(),
        applied_filters_json: value.applied_filters_json().unwrap_or_default().to_owned(),
    })
}
