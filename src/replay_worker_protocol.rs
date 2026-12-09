pub use capture_protocol_core::{CommandKind, Source, read_packet, wire};

use capture_protocol_core::{
    CommonMessage, DeviceDescriptor, FramePacket, ProtocolError, encode_packet,
    encode_packet_bounded,
};
use event_filters::{FilterCounts, FilterKind, FilterSpec, FilterStageCounts};
use flatbuffers::{FlatBufferBuilder, WIPOffset};
use native_preview::NativePreviewFrame;

pub const MAX_CONTROL_QUEUE: usize = 64;
pub const CONFIGURATION_SCHEMA_VERSION: u16 = 1;
pub const INITIAL_CONFIGURATION_REQUEST_ID: u64 = 1;
pub const MIN_PLAYBACK_RATE: f64 = 0.1;
pub const MAX_PLAYBACK_RATE: f64 = 2.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub name: String,
    pub serial: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub kind: CommandKind,
    pub path: String,
    pub accumulation_ms: u32,
    pub recording_context: capture_protocol_core::recording_context::RecordingContext,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisualizationSettings {
    pub target_fps: u16,
    pub accumulation_ms: u32,
    pub sampling_policy: wire::VisualizationSamplingPolicy,
    pub display_mode: wire::DisplayMode,
    pub display_preset: wire::DisplayPreset,
}

impl Default for VisualizationSettings {
    fn default() -> Self {
        Self {
            target_fps: 120,
            accumulation_ms: 50,
            sampling_policy: wire::VisualizationSamplingPolicy::ReplaceLatest,
            display_mode: wire::DisplayMode::Manual,
            display_preset: wire::DisplayPreset::Balanced,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayConfigurationRequest {
    pub session_generation: u64,
    pub request_id: u64,
    pub acknowledged_request_id: u64,
    pub visualization: VisualizationSettings,
    pub runtime_state_unchanged: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlaybackSelection {
    #[default]
    Empty,
    InPoint {
        in_point_us: u64,
    },
    OutPointExclusive {
        out_point_us_exclusive: u64,
    },
    Committed(SensorTimeRange),
}

impl PlaybackSelection {
    pub fn from_endpoints(
        in_point_us: Option<u64>,
        out_point_us_exclusive: Option<u64>,
    ) -> Result<Self, PlaybackSelectionError> {
        match (in_point_us, out_point_us_exclusive) {
            (Some(in_point_us), Some(out_point_us_exclusive)) => Ok(Self::Committed(
                SensorTimeRange::new(in_point_us, out_point_us_exclusive)?,
            )),
            (Some(in_point_us), None) => Ok(Self::InPoint { in_point_us }),
            (None, Some(out_point_us_exclusive)) => Ok(Self::OutPointExclusive {
                out_point_us_exclusive,
            }),
            (None, None) => Ok(Self::Empty),
        }
    }

    pub fn in_point_us(self) -> Option<u64> {
        match self {
            Self::InPoint { in_point_us } => Some(in_point_us),
            Self::Committed(range) => Some(range.start_us),
            Self::Empty | Self::OutPointExclusive { .. } => None,
        }
    }

    pub fn out_point_us_exclusive(self) -> Option<u64> {
        match self {
            Self::OutPointExclusive {
                out_point_us_exclusive,
            } => Some(out_point_us_exclusive),
            Self::Committed(range) => Some(range.end_us_exclusive),
            Self::Empty | Self::InPoint { .. } => None,
        }
    }

    pub fn committed(self) -> Option<SensorTimeRange> {
        match self {
            Self::Committed(range) => Some(range),
            _ => None,
        }
    }

    pub fn with_in_point(self, in_point_us: u64) -> Result<Self, PlaybackSelectionError> {
        match self {
            Self::OutPointExclusive {
                out_point_us_exclusive,
            } => Ok(Self::Committed(SensorTimeRange::new(
                in_point_us,
                out_point_us_exclusive,
            )?)),
            Self::Committed(range) => Ok(Self::Committed(SensorTimeRange::new(
                in_point_us,
                range.end_us_exclusive,
            )?)),
            Self::Empty | Self::InPoint { .. } => Ok(Self::InPoint { in_point_us }),
        }
    }

    pub fn with_out_point_exclusive(
        self,
        out_point_us_exclusive: u64,
    ) -> Result<Self, PlaybackSelectionError> {
        match self {
            Self::InPoint { in_point_us } => Ok(Self::Committed(SensorTimeRange::new(
                in_point_us,
                out_point_us_exclusive,
            )?)),
            Self::Committed(range) => Ok(Self::Committed(SensorTimeRange::new(
                range.start_us,
                out_point_us_exclusive,
            )?)),
            Self::Empty | Self::OutPointExclusive { .. } => Ok(Self::OutPointExclusive {
                out_point_us_exclusive,
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorTimeRange {
    pub start_us: u64,
    pub end_us_exclusive: u64,
}

impl SensorTimeRange {
    pub fn new(start_us: u64, end_us_exclusive: u64) -> Result<Self, PlaybackSelectionError> {
        if end_us_exclusive <= start_us {
            return Err(PlaybackSelectionError::EmptyRange {
                start_us,
                end_us_exclusive,
            });
        }
        Ok(Self {
            start_us,
            end_us_exclusive,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackSelectionError {
    EmptyRange {
        start_us: u64,
        end_us_exclusive: u64,
    },
}

impl std::fmt::Display for PlaybackSelectionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyRange { .. } => {
                formatter.write_str("the replay in point must precede the exclusive out point")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayCommand {
    pub generation: u64,
    pub request_id: u64,
    pub source_generation: u64,
    pub input_path: Option<String>,
    pub operation: ReplayOperation,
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
    },
    StepBackward {
        from_sensor_time_us: u64,
        to_sensor_time_us: u64,
    },
    StepForward {
        from_sensor_time_us: u64,
        to_sensor_time_us: u64,
    },
    SetInPoint {
        sensor_time_us: u64,
    },
    SetOutPoint {
        end_us_exclusive: u64,
    },
    SetRange {
        start_us: u64,
        end_us_exclusive: u64,
    },
    SelectRange {
        start_us: u64,
        end_us_exclusive: u64,
    },
    SetFilters {
        filters: Vec<FilterSpec>,
        preserve_original_events: bool,
    },
    SetBypass {
        bypassed: bool,
        preserve_original_events: bool,
    },
    ResetFilters {
        preserve_original_events: bool,
    },
    ExportClip {
        start_us: u64,
        end_us_exclusive: u64,
        clip_mode: wire::ClipExportMode,
        output_path: Option<String>,
        filters: Vec<FilterSpec>,
    },
    SetPlaybackLoop {
        enabled: bool,
    },
    RelocateSource,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ControlMessage {
    Command(Command),
    Configuration(DisplayConfigurationRequest),
    Replay(ReplayCommand),
    ExportCancel { generation: u64, request_id: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeError {
    pub category: &'static str,
    pub message: String,
    pub fatal: bool,
}

impl DecodeError {
    fn control(message: impl Into<String>) -> Self {
        Self {
            category: "control",
            message: message.into(),
            fatal: false,
        }
    }

    fn command(message: impl Into<String>) -> Self {
        Self {
            category: "command",
            message: message.into(),
            fatal: false,
        }
    }

    fn configuration(message: impl Into<String>) -> Self {
        Self {
            category: "configuration",
            message: message.into(),
            fatal: false,
        }
    }

    fn replay(message: impl Into<String>) -> Self {
        Self {
            category: "replay_analysis",
            message: message.into(),
            fatal: false,
        }
    }
}

pub fn decode_control(bytes: &[u8]) -> Result<ControlMessage, DecodeError> {
    let envelope = capture_protocol_core::decode_envelope(bytes)
        .map_err(|error| DecodeError::control(error.to_string()))?;
    match envelope.payload_type() {
        wire::Payload::Command => {
            let command = envelope
                .payload_as_command()
                .ok_or_else(|| DecodeError::command("missing command payload"))?;
            let recording_context =
                capture_protocol_core::recording_context::command_context(command)
                    .map_err(DecodeError::command)?;
            Ok(ControlMessage::Command(Command {
                kind: CommandKind::from_wire(command.kind())
                    .ok_or_else(|| DecodeError::command("unknown command kind"))?,
                path: command.path().unwrap_or_default().to_owned(),
                accumulation_ms: command.accumulation_ms(),
                recording_context,
            }))
        }
        wire::Payload::ConfigurationState => {
            let state = envelope
                .payload_as_configuration_state()
                .ok_or_else(|| DecodeError::configuration("missing configuration payload"))?;
            if state.configuration_schema_version() != CONFIGURATION_SCHEMA_VERSION {
                return Err(DecodeError::configuration(
                    "unsupported configuration schema version",
                ));
            }
            if state.session_generation() == 0 {
                return Err(DecodeError::configuration(
                    "configuration session generation is zero",
                ));
            }
            if state.request_id() == 0 {
                return Err(DecodeError::configuration(
                    "configuration request id is zero",
                ));
            }
            if state.acknowledged_request_id() != 0 {
                return Err(DecodeError::configuration(
                    "display request must not acknowledge a request",
                ));
            }
            if state.error().is_some_and(|error| !error.is_empty()) {
                return Err(DecodeError::configuration(
                    "display request must not carry an error",
                ));
            }
            let visualization = state
                .visualization()
                .ok_or_else(|| DecodeError::configuration("missing visualization settings"))?;
            Ok(ControlMessage::Configuration(DisplayConfigurationRequest {
                session_generation: state.session_generation(),
                request_id: state.request_id(),
                acknowledged_request_id: state.acknowledged_request_id(),
                visualization: decode_visualization(visualization)?,
                runtime_state_unchanged: configuration_runtime_state_unchanged(&state),
            }))
        }
        wire::Payload::ReplayAnalysisRequest => {
            let request = envelope
                .payload_as_replay_analysis_request()
                .ok_or_else(|| DecodeError::replay("missing replay request payload"))?;
            if request.generation() == 0 || request.request_id() == 0 {
                return Err(DecodeError::replay(
                    "replay request generation or request id is zero",
                ));
            }
            if request.range_end_us_exclusive_hi() != 0 {
                return Err(DecodeError::replay(
                    "replay range end exceeds the uint64 sensor boundary",
                ));
            }
            let filters = request
                .filters()
                .map(|values| {
                    values
                        .iter()
                        .map(decode_filter)
                        .collect::<Result<Vec<_>, _>>()
                })
                .transpose()?
                .unwrap_or_default();
            let operation = decode_replay_operation(request.operation(), &request, filters)?;
            Ok(ControlMessage::Replay(ReplayCommand {
                generation: request.generation(),
                request_id: request.request_id(),
                source_generation: request.source_generation(),
                input_path: request.input_path().map(str::to_owned),
                operation,
            }))
        }
        wire::Payload::ReplayExportCancelRequest => {
            let cancel = envelope
                .payload_as_replay_export_cancel_request()
                .ok_or_else(|| DecodeError::replay("missing export cancel payload"))?;
            Ok(ControlMessage::ExportCancel {
                generation: cancel.generation(),
                request_id: cancel.export_request_id(),
            })
        }
        other => Err(DecodeError::control(format!(
            "unsupported control payload {}",
            other.variant_name().unwrap_or("unknown")
        ))),
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum WorkerMessage {
    Ready {
        source: wire::Source,
        device: Option<DeviceInfo>,
        sensor_clock_us: u64,
    },
    Configuration {
        session_generation: u64,
        request_id: u64,
        apply_status: wire::ApplyStatus,
        readback_mode: wire::ReadbackMode,
        acknowledged_request_id: u64,
        visualization: VisualizationSettings,
        error: Option<String>,
    },
    Diagnostics(DecodedDiagnostics),
    Frame {
        sequence: u64,
        width: u32,
        height: u32,
        sensor_width: u32,
        sensor_height: u32,
        sensor_clock_us: u64,
        pixels: Vec<u8>,
    },
    Error {
        category: String,
        message: String,
    },
    Finished {
        total_events: u64,
        elapsed_seconds: f64,
        error: Option<String>,
    },
    ReplayReady {
        generation: u64,
        snapshot: DecodedReplaySnapshot,
    },
    ReplayResult {
        generation: u64,
        request_id: u64,
        outcome: wire::ReplayAnalysisOutcomeKind,
        temporal_state_reset: bool,
        message: Option<String>,
        snapshot: Option<DecodedReplaySnapshot>,
        receipt: Option<DecodedExportReceipt>,
    },
    ReplayProgress {
        generation: u64,
        request_id: u64,
        progress: DecodedExportProgress,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportProgress {
    pub input_events: u64,
    pub input_triggers: u64,
    pub selected_events: u64,
    pub selected_triggers: u64,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportReceipt {
    pub input_path: String,
    pub input_device: u64,
    pub input_inode: u64,
    pub input_size_bytes: u64,
    pub input_modified_ns: u64,
    pub input_capture_id: Option<String>,
    pub output_path: String,
    pub start_sensor_time_us: u64,
    pub end_sensor_time_us_exclusive: u64,
    pub clip_type: wire::ClipExportMode,
    pub events_written: u64,
    pub triggers_written: u64,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
    pub output_file_bytes: u64,
    pub applied_filters_json: String,
}

pub type DecodedExportProgress = ExportProgress;
pub type DecodedExportReceipt = ExportReceipt;

#[derive(Clone, Debug, PartialEq)]
pub struct DecodedDiagnostics {
    pub sensor_clock_us: Option<u64>,
    pub total_events: Option<u64>,
    pub positive_events: Option<u64>,
    pub negative_events: Option<u64>,
    pub driver_status_available: bool,
    pub dropped_packets_available: bool,
    pub preview_sequence: Option<u64>,
    pub preview_fps: Option<f64>,
    pub accumulation_ms: Option<u32>,
    pub preview_paused: bool,
    pub skipped_batches: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DecodedReplaySnapshot {
    pub source_path: String,
    pub start_us: u64,
    pub end_us_inclusive: u64,
    pub cursor_us: u64,
    pub playing: bool,
    pub playback_loop: bool,
    pub previous_step_target_us: Option<u64>,
    pub next_step_target_us: Option<u64>,
    pub width: u32,
    pub height: u32,
    pub rate: f64,
    pub playback: PlaybackSelection,
    pub filters: Vec<FilterSpec>,
    pub filters_bypassed: bool,
    pub filter_counts: Option<FilterCounts>,
    pub activity_on: Vec<u32>,
    pub activity_off: Vec<u32>,
    pub activity_bins: usize,
}

pub fn decode_worker_message(bytes: &[u8]) -> Result<WorkerMessage, DecodeError> {
    capture_protocol_core::decode_size_prefixed_ext(bytes, &mut 0, decode_replay_extension).map_err(
        |error| DecodeError {
            category: "protocol",
            message: error.to_string(),
            fatal: true,
        },
    )
}

fn decode_replay_extension(
    payload_type: wire::Payload,
    envelope: &wire::Envelope<'_>,
) -> Result<WorkerMessage, ProtocolError> {
    let message = match payload_type {
        wire::Payload::ReplayAnalysisReady => {
            decode_replay_ready(envelope).map_err(|message| ProtocolError::Extension {
                payload_type,
                message,
            })?
        }
        wire::Payload::ReplayAnalysisResult => {
            decode_replay_result(envelope).map_err(|message| ProtocolError::Extension {
                payload_type,
                message,
            })?
        }
        wire::Payload::ReplayAnalysisProgressEvent => {
            decode_replay_progress(envelope).map_err(|message| ProtocolError::Extension {
                payload_type,
                message,
            })?
        }
        other => {
            return Err(ProtocolError::UnsupportedPayload(other));
        }
    };
    Ok(message)
}

fn decode_replay_ready(envelope: &wire::Envelope<'_>) -> Result<WorkerMessage, String> {
    let ready = envelope
        .payload_as_replay_analysis_ready()
        .ok_or_else(|| "missing ReplayAnalysisReady payload".to_owned())?;
    let snapshot = ready
        .snapshot()
        .ok_or_else(|| "missing replay snapshot".to_owned())?;
    Ok(WorkerMessage::ReplayReady {
        generation: ready.generation(),
        snapshot: decode_snapshot(snapshot)?,
    })
}

fn decode_replay_result(envelope: &wire::Envelope<'_>) -> Result<WorkerMessage, String> {
    let result = envelope
        .payload_as_replay_analysis_result()
        .ok_or_else(|| "missing ReplayAnalysisResult payload".to_owned())?;
    Ok(WorkerMessage::ReplayResult {
        generation: result.generation(),
        request_id: result.request_id(),
        outcome: result.outcome(),
        temporal_state_reset: result.temporal_state_reset(),
        message: result.message().map(str::to_owned),
        snapshot: result.snapshot().map(decode_snapshot).transpose()?,
        receipt: result.receipt().map(decode_export_receipt).transpose()?,
    })
}

fn decode_replay_progress(envelope: &wire::Envelope<'_>) -> Result<WorkerMessage, String> {
    let event = envelope
        .payload_as_replay_analysis_progress_event()
        .ok_or_else(|| "missing ReplayAnalysisProgressEvent payload".to_owned())?;
    let progress = event
        .progress()
        .ok_or_else(|| "missing clip export progress".to_owned())?;
    Ok(WorkerMessage::ReplayProgress {
        generation: event.generation(),
        request_id: event.request_id(),
        progress: DecodedExportProgress {
            input_events: progress.input_events(),
            input_triggers: progress.input_triggers(),
            selected_events: progress.selected_events(),
            selected_triggers: progress.selected_triggers(),
            decoded_sensor_bytes: progress.decoded_sensor_bytes(),
            output_payload_bytes: progress.output_payload_bytes(),
        },
    })
}

fn decode_export_receipt(value: wire::ClipExportReceipt<'_>) -> Result<ExportReceipt, String> {
    let identity = value
        .input_identity()
        .ok_or_else(|| "clip receipt is missing its input identity".to_owned())?;
    Ok(ExportReceipt {
        input_path: identity
            .path()
            .ok_or_else(|| "clip receipt is missing its input path".to_owned())?
            .to_owned(),
        input_device: identity.device(),
        input_inode: identity.inode(),
        input_size_bytes: identity.size_bytes(),
        input_modified_ns: identity.modified_ns(),
        input_capture_id: identity.capture_id().map(str::to_owned),
        output_path: value
            .output_path()
            .ok_or_else(|| "clip receipt is missing its output path".to_owned())?
            .to_owned(),
        start_sensor_time_us: value.start_sensor_time_us(),
        end_sensor_time_us_exclusive: value.end_sensor_time_us_exclusive_lo(),
        clip_type: value.clip_type(),
        events_written: value.events_written(),
        triggers_written: value.triggers_written(),
        decoded_sensor_bytes: value.decoded_sensor_bytes(),
        output_payload_bytes: value.output_payload_bytes(),
        output_file_bytes: value.output_file_bytes(),
        applied_filters_json: value.applied_filters_json().unwrap_or_default().to_owned(),
    })
}

impl From<CommonMessage> for WorkerMessage {
    fn from(message: CommonMessage) -> Self {
        match message {
            CommonMessage::Ready {
                source,
                device,
                sensor_clock_us,
            } => Self::Ready {
                source: source.wire_source(),
                device: device.map(|device| DeviceInfo {
                    name: device.name,
                    serial: device.serial,
                    width: device.width,
                    height: device.height,
                }),
                sensor_clock_us,
            },
            CommonMessage::Diagnostics(diagnostics) => {
                let acquisition = diagnostics.acquisition;
                let preview = diagnostics.preview;
                Self::Diagnostics(DecodedDiagnostics {
                    sensor_clock_us: acquisition.sensor_clock_us,
                    total_events: acquisition.total_events,
                    positive_events: acquisition.positive_events,
                    negative_events: acquisition.negative_events,
                    driver_status_available: acquisition.driver_status_available,
                    dropped_packets_available: acquisition.dropped_packets_available,
                    preview_sequence: preview.sequence,
                    preview_fps: preview.fps,
                    accumulation_ms: preview.accumulation_ms,
                    preview_paused: preview.paused,
                    skipped_batches: preview.skipped_batches,
                })
            }
            CommonMessage::Frame(frame) => Self::Frame {
                sequence: frame.sequence,
                width: frame.width,
                height: frame.height,
                sensor_width: frame.sensor_width,
                sensor_height: frame.sensor_height,
                sensor_clock_us: frame.sensor_clock_us,
                pixels: frame.pixels,
            },
            CommonMessage::Error { category, message } => Self::Error { category, message },
            CommonMessage::Finished {
                total_events,
                elapsed_seconds,
                error,
            } => Self::Finished {
                total_events,
                elapsed_seconds,
                error,
            },
            CommonMessage::ConfigurationState(state) => {
                let visualization = VisualizationSettings {
                    target_fps: state.visualization.target_fps,
                    accumulation_ms: state.visualization.accumulation_ms,
                    sampling_policy: state.visualization.sampling_policy,
                    display_mode: state.visualization.display_mode,
                    display_preset: state.visualization.display_preset,
                };
                Self::Configuration {
                    session_generation: state.session_generation,
                    request_id: state.request_id,
                    apply_status: state.apply_status,
                    readback_mode: state.readback_mode,
                    acknowledged_request_id: state.acknowledged_request_id,
                    visualization,
                    error: state.error,
                }
            }
            CommonMessage::Command(_) => Self::Error {
                category: "control".to_owned(),
                message: "worker received a command instead of a worker message".to_owned(),
            },
            other => Self::Error {
                category: "control".to_owned(),
                message: format!("unsupported worker payload {other:?}"),
            },
        }
    }
}

fn filter_kind_to_wire(kind: FilterKind) -> wire::ReplayFilterKind {
    match kind {
        FilterKind::TemporalRange => wire::ReplayFilterKind::TemporalRange,
        FilterKind::SpatialRoi => wire::ReplayFilterKind::SpatialRoi,
        FilterKind::Polarity => wire::ReplayFilterKind::Polarity,
        FilterKind::PerPixelRefractory => wire::ReplayFilterKind::PerPixelRefractory,
        FilterKind::SpatiotemporalNeighbor => wire::ReplayFilterKind::SpatiotemporalNeighbor,
    }
}

fn decode_filter(value: wire::ReplayFilterSpec<'_>) -> Result<FilterSpec, DecodeError> {
    let kind = value.kind();
    match kind {
        wire::ReplayFilterKind::TemporalRange => {
            let high = value.end_us_exclusive_hi();
            let low = value.end_us_exclusive_lo();
            if high > 1 || (high == 1 && low != 0) {
                return Err(DecodeError::replay(
                    "temporal range end exceeds the 2^64 sensor boundary",
                ));
            }
            Ok(FilterSpec::TemporalRange {
                start_us: value.start_us(),
                end_us_exclusive: (u128::from(high) << 64) | u128::from(low),
            })
        }
        wire::ReplayFilterKind::SpatialRoi => Ok(FilterSpec::SpatialRoi {
            x_min: value.x_min(),
            y_min: value.y_min(),
            x_max_exclusive: value.x_max_exclusive(),
            y_max_exclusive: value.y_max_exclusive(),
        }),
        wire::ReplayFilterKind::Polarity => Ok(FilterSpec::Polarity {
            include_on: value.include_on(),
            include_off: value.include_off(),
        }),
        wire::ReplayFilterKind::PerPixelRefractory => Ok(FilterSpec::PerPixelRefractory {
            refractory_us: value.refractory_us(),
        }),
        wire::ReplayFilterKind::SpatiotemporalNeighbor => Ok(FilterSpec::SpatiotemporalNeighbor {
            time_window_us: value.time_window_us(),
            radius_px: value.radius_px(),
            min_neighbors: value.min_neighbors(),
        }),
        _ => Err(DecodeError::replay("unknown replay filter kind")),
    }
}

fn encode_filter<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    filter: &FilterSpec,
) -> WIPOffset<wire::ReplayFilterSpec<'a>> {
    let mut args = wire::ReplayFilterSpecArgs {
        kind: filter_kind_to_wire(filter.kind()),
        ..Default::default()
    };
    match filter {
        FilterSpec::TemporalRange {
            start_us,
            end_us_exclusive,
        } => {
            args.start_us = *start_us;
            args.end_us_exclusive_hi = (*end_us_exclusive >> 64) as u64;
            args.end_us_exclusive_lo = *end_us_exclusive as u64;
        }
        FilterSpec::SpatialRoi {
            x_min,
            y_min,
            x_max_exclusive,
            y_max_exclusive,
        } => {
            args.x_min = *x_min;
            args.y_min = *y_min;
            args.x_max_exclusive = *x_max_exclusive;
            args.y_max_exclusive = *y_max_exclusive;
        }
        FilterSpec::Polarity {
            include_on,
            include_off,
        } => {
            args.include_on = *include_on;
            args.include_off = *include_off;
        }
        FilterSpec::PerPixelRefractory { refractory_us } => {
            args.refractory_us = *refractory_us;
        }
        FilterSpec::SpatiotemporalNeighbor {
            time_window_us,
            radius_px,
            min_neighbors,
        } => {
            args.time_window_us = *time_window_us;
            args.radius_px = *radius_px;
            args.min_neighbors = *min_neighbors;
        }
    }
    wire::ReplayFilterSpec::create(builder, &args)
}

fn decode_filter_counts(value: wire::ReplayFilterCounts<'_>) -> Result<FilterCounts, String> {
    let mut stages = Vec::new();
    if let Some(values) = value.stages() {
        for stage in values.iter() {
            let kind = match stage.kind() {
                wire::ReplayFilterKind::TemporalRange => FilterKind::TemporalRange,
                wire::ReplayFilterKind::SpatialRoi => FilterKind::SpatialRoi,
                wire::ReplayFilterKind::Polarity => FilterKind::Polarity,
                wire::ReplayFilterKind::PerPixelRefractory => FilterKind::PerPixelRefractory,
                wire::ReplayFilterKind::SpatiotemporalNeighbor => {
                    FilterKind::SpatiotemporalNeighbor
                }
                _ => return Err("unknown replay filter count kind".to_owned()),
            };
            stages.push(FilterStageCounts {
                kind,
                input_count: stage.input_count(),
                retained_count: stage.retained_count(),
            });
        }
    }
    Ok(FilterCounts {
        input_count: value.input_count(),
        retained_count: value.retained_count(),
        stages,
    })
}

fn encode_filter_counts<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    counts: &FilterCounts,
) -> WIPOffset<wire::ReplayFilterCounts<'a>> {
    let stages = counts
        .stages
        .iter()
        .map(|stage| {
            wire::ReplayFilterStageCounts::create(
                builder,
                &wire::ReplayFilterStageCountsArgs {
                    kind: filter_kind_to_wire(stage.kind),
                    input_count: stage.input_count,
                    retained_count: stage.retained_count,
                    rejected_count: stage.rejected_count(),
                },
            )
        })
        .collect::<Vec<_>>();
    let stages = builder.create_vector(&stages);
    wire::ReplayFilterCounts::create(
        builder,
        &wire::ReplayFilterCountsArgs {
            input_count: counts.input_count,
            retained_count: counts.retained_count,
            rejected_count: counts.rejected_count(),
            stages: Some(stages),
        },
    )
}

fn decode_filter_chain(
    values: Option<
        flatbuffers::Vector<'_, flatbuffers::ForwardsUOffset<wire::ReplayFilterSpec<'_>>>,
    >,
) -> Result<Vec<FilterSpec>, String> {
    let Some(values) = values else {
        return Ok(Vec::new());
    };
    if values.len() > event_filters::MAX_FILTER_COUNT {
        return Err("replay snapshot filter chain exceeds five stages".to_owned());
    }
    values
        .iter()
        .map(|value| decode_filter(value).map_err(|error| error.message))
        .collect()
}

fn decode_snapshot(
    snapshot: wire::ReplayAnalysisSnapshot<'_>,
) -> Result<DecodedReplaySnapshot, String> {
    let timeline = snapshot
        .timeline()
        .ok_or_else(|| "missing replay timeline".to_owned())?;
    let activity_bins = timeline
        .activity_on()
        .map(|values| values.len())
        .unwrap_or_default();
    if timeline
        .activity_off()
        .map(|values| values.len())
        .unwrap_or_default()
        != activity_bins
    {
        return Err("replay activity vectors disagree".to_owned());
    }
    if activity_bins > 256 {
        return Err("replay activity exceeds 256 bins".to_owned());
    }
    if timeline.out_point_us_exclusive_hi() != 0 {
        return Err("replay out point exceeds the uint64 sensor boundary".to_owned());
    }
    let playback = PlaybackSelection::from_endpoints(
        timeline.has_in_point().then_some(timeline.in_point_us()),
        timeline
            .has_out_point()
            .then_some(timeline.out_point_us_exclusive_lo()),
    )
    .map_err(|error| format!("mismatched replay in and out points: {error}"))?;
    Ok(DecodedReplaySnapshot {
        source_path: timeline
            .source_path()
            .ok_or_else(|| "replay timeline has no source path".to_owned())?
            .to_owned(),
        start_us: timeline.start_us(),
        end_us_inclusive: timeline.end_us_inclusive(),
        cursor_us: timeline.cursor_us(),
        playing: timeline.playing(),
        playback_loop: timeline.playback_loop(),
        previous_step_target_us: timeline
            .has_previous_step_target()
            .then_some(timeline.previous_step_target_us()),
        next_step_target_us: timeline
            .has_next_step_target()
            .then_some(timeline.next_step_target_us()),
        width: timeline.width(),
        height: timeline.height(),
        rate: timeline.rate(),
        playback,
        filters: decode_filter_chain(snapshot.filters())?,
        filters_bypassed: snapshot.filters_bypassed(),
        filter_counts: snapshot
            .filter_counts()
            .map(decode_filter_counts)
            .transpose()?,
        activity_on: timeline
            .activity_on()
            .map(|values| values.iter().collect())
            .unwrap_or_default(),
        activity_off: timeline
            .activity_off()
            .map(|values| values.iter().collect())
            .unwrap_or_default(),
        activity_bins,
    })
}

fn decode_visualization(
    value: wire::VisualizationSettings<'_>,
) -> Result<VisualizationSettings, DecodeError> {
    if !(1..=240).contains(&value.target_fps())
        || !(1..=10_000).contains(&value.accumulation_ms())
        || value.sampling_policy() != wire::VisualizationSamplingPolicy::ReplaceLatest
        || value.display_mode().variant_name().is_none()
        || value.display_preset().variant_name().is_none()
    {
        return Err(DecodeError::configuration(
            "visualization settings are outside replay bounds",
        ));
    }
    Ok(VisualizationSettings {
        target_fps: value.target_fps(),
        accumulation_ms: value.accumulation_ms(),
        sampling_policy: value.sampling_policy(),
        display_mode: value.display_mode(),
        display_preset: value.display_preset(),
    })
}

fn configuration_runtime_state_unchanged(state: &wire::ConfigurationState<'_>) -> bool {
    if state.current().is_some()
        || state.applied().is_some()
        || state.current_origin() != wire::ValueOrigin::Unknown
        || state.applied_origin() != wire::ValueOrigin::Unknown
        || state.apply_status() != wire::ApplyStatus::NotRequested
        || state.readback_mode() != wire::ReadbackMode::Unavailable
    {
        return false;
    }
    let Some(requested) = state.requested() else {
        return false;
    };
    let Some(biases) = requested.biases() else {
        return false;
    };
    if biases.pr() != 0
        || biases.fo() != 0
        || biases.hpf() != 0
        || biases.diff_on() != 0
        || biases.diff() != 0
        || biases.diff_off() != 0
        || biases.inv() != 0
        || biases.refr() != 0
        || biases.reqpuy() != 0
        || biases.reqpux() != 0
        || biases.sendreqpdy() != 0
        || biases.unknown_1() != 0
        || biases.unknown_2() != 0
        || requested.mask_intersection_only()
        || !requested.enable_external_trigger()
        || requested.clock() != wire::ClockValue::Internal
        || requested.rate_limiter().is_some()
        || !requested.enable_output()
    {
        return false;
    }
    let Some(x_mask) = requested.x_mask() else {
        return false;
    };
    let Some(y_mask) = requested.y_mask() else {
        return false;
    };
    let Some(pixel_mask) = requested.pixel_mask() else {
        return false;
    };
    if x_mask.len() != 20
        || y_mask.len() != 12
        || pixel_mask.len() != 21
        || x_mask.iter().any(|value| value != 0)
        || y_mask.iter().any(|value| value != 0)
        || pixel_mask.iter().any(|value| value != 0)
    {
        return false;
    }
    let Some(transport) = state.transport() else {
        return false;
    };
    if transport.raw()
        || transport.iterator_timeout_seconds_present()
        || transport.serial_selector().is_some()
        || transport.address_selector().is_some()
        || transport.iterator_maximum_raw_packets() != 64
    {
        return false;
    }
    let Some(ring) = transport.ring() else {
        return false;
    };
    if ring.buffer_length() != 131_072
        || ring.ring_length() != 4_096
        || ring.parallel_submissions() != 32
    {
        return false;
    }
    let Some(recording) = state.recording() else {
        return false;
    };
    recording.phase() == wire::RecordingPhase::Idle
        && recording.output_path().is_none()
        && recording.session_generation() == state.session_generation()
        && recording.sensor_configuration_policy()
            == wire::SensorConfigurationPolicy::FreezeDuringRecording
}

fn decode_replay_operation(
    operation: wire::ReplayOperationKind,
    request: &wire::ReplayAnalysisRequest<'_>,
    filters: Vec<FilterSpec>,
) -> Result<ReplayOperation, DecodeError> {
    let preserve_original_events = request.preserve_original_events();
    Ok(match operation {
        wire::ReplayOperationKind::SetPlayback => ReplayOperation::SetPlayback {
            playing: request.playing(),
        },
        wire::ReplayOperationKind::Seek => ReplayOperation::Seek {
            sensor_time_us: request.sensor_time_us(),
        },
        wire::ReplayOperationKind::StepBackward => ReplayOperation::StepBackward {
            from_sensor_time_us: request.from_sensor_time_us(),
            to_sensor_time_us: request.to_sensor_time_us(),
        },
        wire::ReplayOperationKind::StepForward => ReplayOperation::StepForward {
            from_sensor_time_us: request.from_sensor_time_us(),
            to_sensor_time_us: request.to_sensor_time_us(),
        },
        wire::ReplayOperationKind::SetInPoint => ReplayOperation::SetInPoint {
            sensor_time_us: request.sensor_time_us(),
        },
        wire::ReplayOperationKind::SetOutPoint => ReplayOperation::SetOutPoint {
            end_us_exclusive: request.range_end_us_exclusive_lo(),
        },
        wire::ReplayOperationKind::SetRange => ReplayOperation::SetRange {
            start_us: request.range_start_us(),
            end_us_exclusive: request.range_end_us_exclusive_lo(),
        },
        wire::ReplayOperationKind::SelectRange => ReplayOperation::SelectRange {
            start_us: request.range_start_us(),
            end_us_exclusive: request.range_end_us_exclusive_lo(),
        },
        wire::ReplayOperationKind::SetFilters => ReplayOperation::SetFilters {
            filters,
            preserve_original_events,
        },
        wire::ReplayOperationKind::SetBypass => ReplayOperation::SetBypass {
            bypassed: request.bypassed(),
            preserve_original_events,
        },
        wire::ReplayOperationKind::ResetFilters => ReplayOperation::ResetFilters {
            preserve_original_events,
        },
        wire::ReplayOperationKind::ExportClip => ReplayOperation::ExportClip {
            start_us: request.range_start_us(),
            end_us_exclusive: request.range_end_us_exclusive_lo(),
            clip_mode: request.clip_mode(),
            output_path: request.output_path().map(str::to_owned),
            filters,
        },
        wire::ReplayOperationKind::SetRate => ReplayOperation::SetRate {
            rate: request.rate(),
        },
        wire::ReplayOperationKind::RelocateSource => ReplayOperation::RelocateSource,
        wire::ReplayOperationKind::SetPlaybackLoop => ReplayOperation::SetPlaybackLoop {
            enabled: request.playing(),
        },
        _ => return Err(DecodeError::replay("unknown replay operation")),
    })
}

pub fn decode_device_attachment(bytes: &[u8]) -> Result<DeviceInfo, String> {
    let envelope =
        capture_protocol_core::decode_envelope(bytes).map_err(|error| error.to_string())?;
    if envelope.payload_type() != wire::Payload::SessionReady {
        return Err("device attachment is not a SessionReady packet".to_owned());
    }
    let ready = envelope
        .payload_as_session_ready()
        .ok_or_else(|| "device attachment has no SessionReady payload".to_owned())?;
    let device = ready
        .device()
        .ok_or_else(|| "device attachment has no device table".to_owned())?;
    if device.width() == 0
        || device.height() == 0
        || device.width() > u32::from(u16::MAX)
        || device.height() > u32::from(u16::MAX)
    {
        return Err("device attachment geometry is outside uint16 bounds".to_owned());
    }
    Ok(DeviceInfo {
        name: device.name().unwrap_or("Unknown model").to_owned(),
        serial: device.serial().unwrap_or("Unknown serial").to_owned(),
        width: device.width(),
        height: device.height(),
    })
}

fn finish_packet(
    builder: &mut FlatBufferBuilder<'_>,
    payload_type: wire::Payload,
    payload: WIPOffset<flatbuffers::UnionWIPOffset>,
) -> Result<Vec<u8>, String> {
    encode_packet_bounded(builder, payload_type, payload)
        .map_err(|error| format!("protocol packet rejected: {error}"))
}

pub fn session_ready(device: Option<&DeviceInfo>, sensor_clock_us: u64) -> Result<Vec<u8>, String> {
    session_ready_for(Source::Replay, device, sensor_clock_us)
}

pub fn session_ready_for(
    source: Source,
    device: Option<&DeviceInfo>,
    sensor_clock_us: u64,
) -> Result<Vec<u8>, String> {
    let descriptor = device.map(|device| DeviceDescriptor {
        name: device.name.clone(),
        serial: device.serial.clone(),
        width: device.width,
        height: device.height,
        error: None,
    });
    Ok(capture_protocol_core::encode_session_ready(
        source,
        descriptor.as_ref(),
        sensor_clock_us,
    ))
}

pub fn session_error(category: &str, message: &str) -> Result<Vec<u8>, String> {
    Ok(capture_protocol_core::encode_session_error(
        category,
        &capture_protocol_core::bounded_text(message, 8192),
    ))
}

pub fn session_finished(
    total_events: u64,
    elapsed_seconds: f64,
    error: Option<&str>,
) -> Result<Vec<u8>, String> {
    Ok(capture_protocol_core::encode_session_finished(
        total_events,
        elapsed_seconds,
        error
            .map(|message| capture_protocol_core::bounded_text(message, 8192))
            .as_deref(),
    ))
}

pub fn frame_packet(frame: &NativePreviewFrame) -> Result<Vec<u8>, String> {
    capture_protocol_core::encode_frame_packet(&FramePacket {
        sequence: frame.sequence,
        width: frame.width,
        height: frame.height,
        sensor_width: frame.sensor_width,
        sensor_height: frame.sensor_height,
        sensor_clock_us: frame.sensor_clock_us,
        pixels: &frame.pixels,
    })
    .map_err(|error| format!("preview frame is outside the capture protocol bounds: {error}"))
}

#[derive(Clone, Copy, Debug)]
pub struct ReplayDiagnostics {
    pub session_generation: u64,
    pub diagnostic_sequence: u64,
    pub sensor_clock_us: u64,
    pub total_events: u64,
    pub positive_events: u64,
    pub negative_events: u64,
    pub total_rate_hz: f64,
    pub positive_rate_hz: f64,
    pub negative_rate_hz: f64,
    pub preview_sequence: u64,
    pub preview_fps: f64,
    pub accumulation_ms: u32,
    pub preview_paused: bool,
    pub skipped_batches: u64,
    pub processing_ms: f64,
}

pub struct RecordingDiagnosticsView<'a> {
    pub phase: wire::RecordingPhase,
    pub path: Option<&'a str>,
    pub bytes_written: u64,
    pub events_written: u64,
    pub triggers_written: u64,
    pub queue_bytes: u64,
    pub finalized: bool,
    pub error: Option<&'a str>,
    pub outcome: wire::RecordingOutcome,
}

pub fn diagnostics_packet(value: &ReplayDiagnostics) -> Result<Vec<u8>, String> {
    diagnostics_packet_with_recording(
        value,
        RecordingDiagnosticsView {
            phase: wire::RecordingPhase::Idle,
            path: None,
            bytes_written: 0,
            events_written: 0,
            triggers_written: 0,
            queue_bytes: 0,
            finalized: false,
            error: None,
            outcome: wire::RecordingOutcome::Unknown,
        },
    )
}

pub fn diagnostics_packet_with_recording(
    value: &ReplayDiagnostics,
    recording: RecordingDiagnosticsView<'_>,
) -> Result<Vec<u8>, String> {
    Ok(capture_protocol_core::encode_diagnostics(
        &capture_protocol_core::DiagnosticsReport {
            session_generation: value.session_generation,
            diagnostic_sequence: value.diagnostic_sequence,
            acquisition: capture_protocol_core::AcquisitionReport {
                sensor_clock_us: value.sensor_clock_us,
                total_events: value.total_events,
                positive_events: value.positive_events,
                negative_events: value.negative_events,
                total_rate_hz: value.total_rate_hz,
                positive_rate_hz: value.positive_rate_hz,
                negative_rate_hz: value.negative_rate_hz,
                backlog: 0,
                dropped_packets: 0,
                delivery_latency_ms: 0.0,
                driver_status_available: false,
                dropped_packets_available: false,
            },
            recording: capture_protocol_core::RecordingReport {
                phase: recording.phase,
                path: recording.path.map(str::to_owned),
                bytes_written: recording.bytes_written,
                events_written: recording.events_written,
                triggers_written: recording.triggers_written,
                queue_bytes: recording.queue_bytes,
                finalized: recording.finalized,
                error: recording.error.map(str::to_owned),
                outcome: recording.outcome,
                raw_evidence: capture_protocol_core::RawEvidenceReport {
                    phase: wire::RawEvidencePhase::Idle,
                    path: None,
                    bytes_written: 0,
                    blocks_written: 0,
                    blocks_admitted: 0,
                    finalized: false,
                    error: None,
                },
                derived_mcap: capture_protocol_core::DerivedMcapReport {
                    phase: wire::DerivedMcapPhase::Idle,
                    path: recording.path.map(str::to_owned),
                    events_written: recording.events_written,
                    triggers_written: recording.triggers_written,
                    bytes_written: recording.bytes_written,
                    queue_bytes: recording.queue_bytes,
                    queue_high_water_bytes: 0,
                    live_failures: 0,
                    admission_failures: 0,
                    recovery_attempts: 0,
                    derivation_elapsed_ms: 0,
                    finalized: recording.finalized,
                    error: recording.error.map(str::to_owned),
                    piezo_samples_written: 0,
                },
            },
            preview: capture_protocol_core::PreviewReport {
                sequence: value.preview_sequence,
                fps: value.preview_fps,
                accumulation_ms: value.accumulation_ms,
                paused: value.preview_paused,
                skipped_batches: value.skipped_batches,
                processing_ms: value.processing_ms,
                display_adjustment: None,
            },
            visualization: capture_protocol_core::VisualizationReport {
                phase: wire::VisualizationPhase::Disabled,
                sampled_events: 0,
                skipped_batches: 0,
                queue_bytes: 0,
                error: None,
            },
            piezo: capture_protocol_core::PiezoReport {
                phase: wire::PiezoPhase::Absent,
                port: None,
                message: None,
                samples_received: 0,
            },
        },
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigurationOutcome {
    Initial,
    Applied,
    Rejected,
}

#[derive(Clone, Copy, Debug)]
pub struct ConfigurationStatePacket {
    pub session_generation: u64,
    pub request_id: u64,
    pub outcome: ConfigurationOutcome,
    pub visualization: VisualizationSettings,
    pub error: Option<&'static str>,
}

pub fn configuration_state_packet(value: &ConfigurationStatePacket) -> Result<Vec<u8>, String> {
    let mut builder = FlatBufferBuilder::new();
    let requested = default_sensor_configuration(&mut builder);
    let transport = default_transport(&mut builder);
    let visualization = wire::VisualizationSettings::create(
        &mut builder,
        &wire::VisualizationSettingsArgs {
            target_fps: value.visualization.target_fps,
            accumulation_ms: value.visualization.accumulation_ms,
            sampling_policy: value.visualization.sampling_policy,
            display_mode: value.visualization.display_mode,
            display_preset: value.visualization.display_preset,
        },
    );
    let recording = wire::RecordingState::create(
        &mut builder,
        &wire::RecordingStateArgs {
            phase: wire::RecordingPhase::Idle,
            output_path: None,
            session_generation: value.session_generation,
            sensor_configuration_policy: wire::SensorConfigurationPolicy::FreezeDuringRecording,
        },
    );
    let error = value.error.map(|error| builder.create_string(error));
    let state = wire::ConfigurationState::create(
        &mut builder,
        &wire::ConfigurationStateArgs {
            model: wire::DeviceModel::PropheseeEvk4,
            configuration_schema_version: CONFIGURATION_SCHEMA_VERSION,
            session_generation: value.session_generation,
            request_id: value.request_id,
            requested: Some(requested),
            current: None,
            current_origin: wire::ValueOrigin::Unknown,
            applied: None,
            applied_origin: wire::ValueOrigin::Unknown,
            apply_status: match value.outcome {
                ConfigurationOutcome::Rejected => wire::ApplyStatus::Rejected,
                ConfigurationOutcome::Initial | ConfigurationOutcome::Applied => {
                    wire::ApplyStatus::NotRequested
                }
            },
            readback_mode: wire::ReadbackMode::Unavailable,
            acknowledged_request_id: if value.outcome == ConfigurationOutcome::Applied {
                value.request_id
            } else {
                0
            },
            transport: Some(transport),
            visualization: Some(visualization),
            recording: Some(recording),
            error,
        },
    );
    finish_packet(
        &mut builder,
        wire::Payload::ConfigurationState,
        state.as_union_value(),
    )
}

fn default_sensor_configuration<'a>(
    builder: &mut FlatBufferBuilder<'a>,
) -> WIPOffset<wire::DeviceSensorConfiguration<'a>> {
    let biases = wire::Biases::create(builder, &wire::BiasesArgs::default());
    let x_mask = builder.create_vector(&[0_u64; 20]);
    let y_mask = builder.create_vector(&[0_u64; 12]);
    let pixel_mask = builder.create_vector(&[0_u64; 21]);
    wire::DeviceSensorConfiguration::create(
        builder,
        &wire::DeviceSensorConfigurationArgs {
            biases: Some(biases),
            x_mask: Some(x_mask),
            y_mask: Some(y_mask),
            pixel_mask: Some(pixel_mask),
            mask_intersection_only: false,
            enable_external_trigger: true,
            clock: wire::ClockValue::Internal,
            rate_limiter: None,
            enable_output: true,
        },
    )
}

fn default_transport<'a>(
    builder: &mut FlatBufferBuilder<'a>,
) -> WIPOffset<wire::TransportOptions<'a>> {
    let ring = wire::RingConfiguration::create(
        builder,
        &wire::RingConfigurationArgs {
            buffer_length: 131_072,
            ring_length: 4_096,
            parallel_submissions: 32,
        },
    );
    wire::TransportOptions::create(
        builder,
        &wire::TransportOptionsArgs {
            iterator_timeout_seconds_present: false,
            iterator_timeout_seconds: 0.0,
            raw: false,
            serial_selector: None,
            address_selector: None,
            ring: Some(ring),
            iterator_maximum_raw_packets: 64,
        },
    )
}

#[derive(Clone, Copy, Debug)]
pub struct ReplaySnapshot<'a> {
    pub source_path: &'a str,
    pub start_us: u64,
    pub end_us_inclusive: u64,
    pub cursor_us: u64,
    pub playing: bool,
    pub playback_loop: bool,
    pub previous_step_target_us: Option<u64>,
    pub next_step_target_us: Option<u64>,
    pub width: u32,
    pub height: u32,
    pub rate: f64,
    pub playback: PlaybackSelection,
    pub filters: &'a [FilterSpec],
    pub filters_bypassed: bool,
    pub filter_counts: Option<&'a FilterCounts>,
    pub activity_on: &'a [u32],
    pub activity_off: &'a [u32],
}

pub fn replay_ready(generation: u64, snapshot: &ReplaySnapshot<'_>) -> Result<Vec<u8>, String> {
    let mut builder = FlatBufferBuilder::new();
    let snapshot = encode_snapshot(&mut builder, snapshot);
    let ready = wire::ReplayAnalysisReady::create(
        &mut builder,
        &wire::ReplayAnalysisReadyArgs {
            generation,
            snapshot: Some(snapshot),
        },
    );
    finish_packet(
        &mut builder,
        wire::Payload::ReplayAnalysisReady,
        ready.as_union_value(),
    )
}

pub fn replay_result(
    generation: u64,
    request_id: u64,
    applied: bool,
    temporal_state_reset: bool,
    message: Option<&str>,
    snapshot: Option<&ReplaySnapshot<'_>>,
) -> Result<Vec<u8>, String> {
    let mut builder = FlatBufferBuilder::new();
    let snapshot = snapshot.map(|snapshot| encode_snapshot(&mut builder, snapshot));
    let message = message
        .map(|message| builder.create_string(&capture_protocol_core::bounded_text(message, 8192)));
    let result = wire::ReplayAnalysisResult::create(
        &mut builder,
        &wire::ReplayAnalysisResultArgs {
            generation,
            request_id,
            outcome: if applied {
                wire::ReplayAnalysisOutcomeKind::Applied
            } else {
                wire::ReplayAnalysisOutcomeKind::Rejected
            },
            snapshot,
            temporal_state_reset,
            message,
            receipt: None,
        },
    );
    finish_packet(
        &mut builder,
        wire::Payload::ReplayAnalysisResult,
        result.as_union_value(),
    )
}

pub fn replay_export_result(
    generation: u64,
    request_id: u64,
    outcome: wire::ReplayAnalysisOutcomeKind,
    message: Option<&str>,
    receipt: Option<&ExportReceipt>,
) -> Result<Vec<u8>, String> {
    let mut builder = FlatBufferBuilder::new();
    let receipt = receipt.map(|receipt| encode_export_receipt(&mut builder, receipt));
    let message = message
        .map(|message| builder.create_string(&capture_protocol_core::bounded_text(message, 8192)));
    let result = wire::ReplayAnalysisResult::create(
        &mut builder,
        &wire::ReplayAnalysisResultArgs {
            generation,
            request_id,
            outcome,
            snapshot: None,
            temporal_state_reset: false,
            message,
            receipt,
        },
    );
    finish_packet(
        &mut builder,
        wire::Payload::ReplayAnalysisResult,
        result.as_union_value(),
    )
}

fn encode_export_receipt<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    receipt: &ExportReceipt,
) -> WIPOffset<wire::ClipExportReceipt<'a>> {
    let path = builder.create_string(&receipt.input_path);
    let capture_id = receipt
        .input_capture_id
        .as_deref()
        .map(|value| builder.create_string(value));
    let identity = wire::ClipInputIdentity::create(
        builder,
        &wire::ClipInputIdentityArgs {
            path: Some(path),
            device: receipt.input_device,
            inode: receipt.input_inode,
            size_bytes: receipt.input_size_bytes,
            modified_ns: receipt.input_modified_ns,
            capture_id,
        },
    );
    let output_path = builder.create_string(&receipt.output_path);
    let filters = builder.create_string(&capture_protocol_core::bounded_text(
        &receipt.applied_filters_json,
        4096,
    ));
    wire::ClipExportReceipt::create(
        builder,
        &wire::ClipExportReceiptArgs {
            input_identity: Some(identity),
            output_path: Some(output_path),
            start_sensor_time_us: receipt.start_sensor_time_us,
            end_sensor_time_us_exclusive_hi: 0,
            end_sensor_time_us_exclusive_lo: receipt.end_sensor_time_us_exclusive,
            clip_type: receipt.clip_type,
            events_written: receipt.events_written,
            triggers_written: receipt.triggers_written,
            decoded_sensor_bytes: receipt.decoded_sensor_bytes,
            output_payload_bytes: receipt.output_payload_bytes,
            output_file_bytes: receipt.output_file_bytes,
            applied_filters_json: Some(filters),
        },
    )
}

pub fn export_progress_packet(
    generation: u64,
    request_id: u64,
    progress: &ExportProgress,
) -> Result<Vec<u8>, String> {
    let mut builder = FlatBufferBuilder::new();
    let progress = wire::ClipExportProgress::create(
        &mut builder,
        &wire::ClipExportProgressArgs {
            input_events: progress.input_events,
            input_triggers: progress.input_triggers,
            selected_events: progress.selected_events,
            selected_triggers: progress.selected_triggers,
            decoded_sensor_bytes: progress.decoded_sensor_bytes,
            output_payload_bytes: progress.output_payload_bytes,
        },
    );
    let event = wire::ReplayAnalysisProgressEvent::create(
        &mut builder,
        &wire::ReplayAnalysisProgressEventArgs {
            generation,
            request_id,
            progress: Some(progress),
        },
    );
    finish_packet(
        &mut builder,
        wire::Payload::ReplayAnalysisProgressEvent,
        event.as_union_value(),
    )
}

fn encode_snapshot<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    snapshot: &ReplaySnapshot<'_>,
) -> WIPOffset<wire::ReplayAnalysisSnapshot<'a>> {
    let source_path = builder.create_string(snapshot.source_path);
    let activity_on = builder.create_vector(snapshot.activity_on);
    let activity_off = builder.create_vector(snapshot.activity_off);
    let timeline = wire::ReplayTimelineDescriptor::create(
        builder,
        &wire::ReplayTimelineDescriptorArgs {
            source_path: Some(source_path),
            start_us: snapshot.start_us,
            end_us_inclusive: snapshot.end_us_inclusive,
            cursor_us: snapshot.cursor_us,
            playing: snapshot.playing,
            has_in_point: snapshot.playback.in_point_us().is_some(),
            in_point_us: snapshot.playback.in_point_us().unwrap_or(0),
            has_out_point: snapshot.playback.out_point_us_exclusive().is_some(),
            out_point_us_exclusive_hi: 0,
            out_point_us_exclusive_lo: snapshot.playback.out_point_us_exclusive().unwrap_or(0),
            has_previous_step_target: snapshot.previous_step_target_us.is_some(),
            previous_step_target_us: snapshot.previous_step_target_us.unwrap_or(0),
            has_next_step_target: snapshot.next_step_target_us.is_some(),
            next_step_target_us: snapshot.next_step_target_us.unwrap_or(0),
            width: snapshot.width,
            height: snapshot.height,
            rate: snapshot.rate,
            activity_on: Some(activity_on),
            activity_off: Some(activity_off),
            playback_loop: snapshot.playback_loop,
        },
    );
    let filters = snapshot
        .filters
        .iter()
        .map(|filter| encode_filter(builder, filter))
        .collect::<Vec<_>>();
    let filters = builder.create_vector(&filters);
    let filter_counts = snapshot
        .filter_counts
        .map(|counts| encode_filter_counts(builder, counts));
    wire::ReplayAnalysisSnapshot::create(
        builder,
        &wire::ReplayAnalysisSnapshotArgs {
            timeline: Some(timeline),
            filters: Some(filters),
            filters_bypassed: snapshot.filters_bypassed,
            filter_counts,
        },
    )
}

pub fn encode_command(kind: wire::CommandKind) -> Vec<u8> {
    encode_command_with_path(kind, "", 0)
}

pub fn encode_command_with_path(
    kind: wire::CommandKind,
    path: &str,
    accumulation_ms: u32,
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let path = (!path.is_empty()).then(|| builder.create_string(path));
    let command = wire::Command::create(
        &mut builder,
        &wire::CommandArgs {
            kind,
            path,
            accumulation_ms,
            recording_context: None,
            baseline_generation: 0,
        },
    );
    encode_packet(
        &mut builder,
        wire::Payload::Command,
        command.as_union_value(),
    )
}

pub fn encode_display_request(
    session_generation: u64,
    request_id: u64,
    visualization: VisualizationSettings,
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let requested = default_sensor_configuration(&mut builder);
    let transport = default_transport(&mut builder);
    let visualization = wire::VisualizationSettings::create(
        &mut builder,
        &wire::VisualizationSettingsArgs {
            target_fps: visualization.target_fps,
            accumulation_ms: visualization.accumulation_ms,
            sampling_policy: visualization.sampling_policy,
            display_mode: visualization.display_mode,
            display_preset: visualization.display_preset,
        },
    );
    let recording = wire::RecordingState::create(
        &mut builder,
        &wire::RecordingStateArgs {
            phase: wire::RecordingPhase::Idle,
            output_path: None,
            session_generation,
            sensor_configuration_policy: wire::SensorConfigurationPolicy::FreezeDuringRecording,
        },
    );
    let state = wire::ConfigurationState::create(
        &mut builder,
        &wire::ConfigurationStateArgs {
            model: wire::DeviceModel::PropheseeEvk4,
            configuration_schema_version: CONFIGURATION_SCHEMA_VERSION,
            session_generation,
            request_id,
            requested: Some(requested),
            current: None,
            current_origin: wire::ValueOrigin::Unknown,
            applied: None,
            applied_origin: wire::ValueOrigin::Unknown,
            apply_status: wire::ApplyStatus::NotRequested,
            readback_mode: wire::ReadbackMode::Unavailable,
            acknowledged_request_id: 0,
            transport: Some(transport),
            visualization: Some(visualization),
            recording: Some(recording),
            error: None,
        },
    );
    encode_packet(
        &mut builder,
        wire::Payload::ConfigurationState,
        state.as_union_value(),
    )
}

pub fn encode_replay_command(command: &ReplayCommand) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let input_path = builder.create_string(command.input_path.as_deref().unwrap_or(""));
    let mut args = wire::ReplayAnalysisRequestArgs {
        generation: command.generation,
        request_id: command.request_id,
        source_generation: command.source_generation,
        input_path: Some(input_path),
        rate: 1.0,
        ..Default::default()
    };
    match &command.operation {
        ReplayOperation::SetPlayback { playing } => {
            args.operation = wire::ReplayOperationKind::SetPlayback;
            args.playing = *playing;
        }
        ReplayOperation::SetRate { rate } => {
            args.operation = wire::ReplayOperationKind::SetRate;
            args.rate = *rate;
        }
        ReplayOperation::Seek { sensor_time_us } => {
            args.operation = wire::ReplayOperationKind::Seek;
            args.sensor_time_us = *sensor_time_us;
            args.reset_temporal_state = true;
        }
        ReplayOperation::StepBackward {
            from_sensor_time_us,
            to_sensor_time_us,
        } => {
            args.operation = wire::ReplayOperationKind::StepBackward;
            args.from_sensor_time_us = *from_sensor_time_us;
            args.to_sensor_time_us = *to_sensor_time_us;
            args.reset_temporal_state = true;
        }
        ReplayOperation::StepForward {
            from_sensor_time_us,
            to_sensor_time_us,
        } => {
            args.operation = wire::ReplayOperationKind::StepForward;
            args.from_sensor_time_us = *from_sensor_time_us;
            args.to_sensor_time_us = *to_sensor_time_us;
            args.reset_temporal_state = true;
        }
        ReplayOperation::SetInPoint { sensor_time_us } => {
            args.operation = wire::ReplayOperationKind::SetInPoint;
            args.sensor_time_us = *sensor_time_us;
        }
        ReplayOperation::SetOutPoint { end_us_exclusive } => {
            args.operation = wire::ReplayOperationKind::SetOutPoint;
            args.range_end_us_exclusive_lo = *end_us_exclusive;
        }
        ReplayOperation::SetRange {
            start_us,
            end_us_exclusive,
        } => {
            args.operation = wire::ReplayOperationKind::SetRange;
            args.range_start_us = *start_us;
            args.range_end_us_exclusive_lo = *end_us_exclusive;
        }
        ReplayOperation::SelectRange {
            start_us,
            end_us_exclusive,
        } => {
            args.operation = wire::ReplayOperationKind::SelectRange;
            args.range_start_us = *start_us;
            args.range_end_us_exclusive_lo = *end_us_exclusive;
        }
        ReplayOperation::SetFilters {
            filters,
            preserve_original_events,
        } => {
            args.operation = wire::ReplayOperationKind::SetFilters;
            args.preserve_original_events = *preserve_original_events;
            args.reset_temporal_state = true;
            args.filters = Some(encode_filter_chain(&mut builder, filters));
        }
        ReplayOperation::SetBypass {
            bypassed,
            preserve_original_events,
        } => {
            args.operation = wire::ReplayOperationKind::SetBypass;
            args.bypassed = *bypassed;
            args.preserve_original_events = *preserve_original_events;
            args.reset_temporal_state = true;
            args.filters = Some(encode_filter_chain(&mut builder, &[]));
        }
        ReplayOperation::ResetFilters {
            preserve_original_events,
        } => {
            args.operation = wire::ReplayOperationKind::ResetFilters;
            args.preserve_original_events = *preserve_original_events;
            args.reset_temporal_state = true;
            args.filters = Some(encode_filter_chain(&mut builder, &[]));
        }
        ReplayOperation::ExportClip {
            start_us,
            end_us_exclusive,
            clip_mode,
            output_path,
            filters,
        } => {
            args.operation = wire::ReplayOperationKind::ExportClip;
            args.range_start_us = *start_us;
            args.range_end_us_exclusive_lo = *end_us_exclusive;
            args.clip_mode = *clip_mode;
            args.output_path = output_path
                .as_deref()
                .map(|output_path| builder.create_string(output_path));
            args.filters = Some(encode_filter_chain(&mut builder, filters));
        }
        ReplayOperation::SetPlaybackLoop { enabled } => {
            args.operation = wire::ReplayOperationKind::SetPlaybackLoop;
            args.playing = *enabled;
        }
        ReplayOperation::RelocateSource => {
            args.operation = wire::ReplayOperationKind::RelocateSource;
        }
    }
    let payload = wire::ReplayAnalysisRequest::create(&mut builder, &args);
    encode_packet(
        &mut builder,
        wire::Payload::ReplayAnalysisRequest,
        payload.as_union_value(),
    )
}

fn encode_filter_chain<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    filters: &[FilterSpec],
) -> WIPOffset<flatbuffers::Vector<'a, flatbuffers::ForwardsUOffset<wire::ReplayFilterSpec<'a>>>> {
    let filters = filters
        .iter()
        .map(|filter| encode_filter(builder, filter))
        .collect::<Vec<_>>();
    builder.create_vector(&filters)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_attachment_round_trips() {
        let device = DeviceInfo {
            name: "Prophesee EVK4".to_owned(),
            serial: "fixture-serial".to_owned(),
            width: 1_280,
            height: 720,
        };
        let packet = session_ready(Some(&device), 0).expect("ready packet");
        assert_eq!(decode_device_attachment(&packet).expect("device"), device);
        let decoded = decode_worker_message(&packet).expect("worker message");
        assert!(matches!(
            decoded,
            WorkerMessage::Ready {
                source: wire::Source::Replay,
                device: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn unsupported_control_payload_is_typed() {
        let packet = session_ready(None, 0).expect("ready packet");
        let error = decode_control(&packet).expect_err("control payload");
        assert_eq!(error.category, "control");
        assert!(error.message.contains("unsupported control payload"));
    }

    #[test]
    fn typed_replay_commands_round_trip_through_the_wire() {
        let filter = FilterSpec::Polarity {
            include_on: true,
            include_off: false,
        };
        let base = ReplayCommand {
            generation: 7,
            request_id: 11,
            source_generation: 7,
            input_path: Some("/recordings/source.mcap".to_owned()),
            operation: ReplayOperation::SetPlayback { playing: true },
        };
        let operations = [
            ReplayOperation::SetPlayback { playing: false },
            ReplayOperation::SetRate { rate: 1.5 },
            ReplayOperation::Seek {
                sensor_time_us: 1_250,
            },
            ReplayOperation::StepBackward {
                from_sensor_time_us: 1_250,
                to_sensor_time_us: 1_000,
            },
            ReplayOperation::StepForward {
                from_sensor_time_us: 1_250,
                to_sensor_time_us: 1_500,
            },
            ReplayOperation::SetInPoint {
                sensor_time_us: 1_250,
            },
            ReplayOperation::SetOutPoint {
                end_us_exclusive: 8_000,
            },
            ReplayOperation::SetRange {
                start_us: 1_250,
                end_us_exclusive: 8_000,
            },
            ReplayOperation::SelectRange {
                start_us: 1_250,
                end_us_exclusive: 8_000,
            },
            ReplayOperation::SetFilters {
                filters: vec![filter],
                preserve_original_events: true,
            },
            ReplayOperation::SetBypass {
                bypassed: true,
                preserve_original_events: true,
            },
            ReplayOperation::ResetFilters {
                preserve_original_events: true,
            },
            ReplayOperation::ExportClip {
                start_us: 1_250,
                end_us_exclusive: 8_000,
                clip_mode: wire::ClipExportMode::FilteredDerived,
                output_path: Some("/recordings/clip.mcap".to_owned()),
                filters: vec![filter],
            },
            ReplayOperation::SetPlaybackLoop { enabled: true },
            ReplayOperation::RelocateSource,
        ];
        for operation in operations {
            let command = ReplayCommand {
                operation,
                ..base.clone()
            };
            let packet = encode_replay_command(&command);
            assert_eq!(
                decode_control(&packet).expect("typed replay command"),
                ControlMessage::Replay(command)
            );
        }
    }

    #[test]
    fn mismatched_replay_points_are_rejected() {
        let mut builder = FlatBufferBuilder::new();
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
        let packet = finish_packet(
            &mut builder,
            wire::Payload::ReplayAnalysisReady,
            ready.as_union_value(),
        )
        .expect("ready packet");
        let error = decode_worker_message(&packet).expect_err("mismatched points");
        assert!(
            error
                .message
                .contains("mismatched replay in and out points")
        );
    }

    #[test]
    fn replay_packets_decode_through_the_shared_codec() {
        let ready = session_ready(
            Some(&DeviceInfo {
                name: "Prophesee EVK4".to_owned(),
                serial: "fixture-serial".to_owned(),
                width: 320,
                height: 240,
            }),
            0,
        )
        .expect("ready packet");
        assert_eq!(
            capture_protocol_core::decode_size_prefixed(&ready, &mut 0).unwrap(),
            CommonMessage::Ready {
                source: Source::Replay,
                device: Some(DeviceDescriptor {
                    name: "Prophesee EVK4".to_owned(),
                    serial: "fixture-serial".to_owned(),
                    width: 320,
                    height: 240,
                    error: None,
                }),
                sensor_clock_us: 0,
            }
        );

        let error = session_error("acquisition", &"x".repeat(9_000)).expect("error packet");
        let CommonMessage::Error { category, message } =
            capture_protocol_core::decode_size_prefixed(&error, &mut 0).unwrap()
        else {
            panic!("error packet expected");
        };
        assert_eq!(category, "acquisition");
        assert_eq!(message.len(), 8_192);

        let finished = session_finished(42, 1.25, Some("stopped")).expect("finished packet");
        assert_eq!(
            capture_protocol_core::decode_size_prefixed(&finished, &mut 0).unwrap(),
            CommonMessage::Finished {
                total_events: 42,
                elapsed_seconds: 1.25,
                error: Some("stopped".to_owned()),
            }
        );

        let diagnostics = diagnostics_packet(&ReplayDiagnostics {
            session_generation: 73,
            diagnostic_sequence: 4,
            sensor_clock_us: 1_000,
            total_events: 42,
            positive_events: 30,
            negative_events: 12,
            total_rate_hz: 1_000.5,
            positive_rate_hz: 700.25,
            negative_rate_hz: 300.25,
            preview_sequence: 9,
            preview_fps: 59.5,
            accumulation_ms: 50,
            preview_paused: true,
            skipped_batches: 3,
            processing_ms: 8.25,
        })
        .expect("diagnostics packet");
        let WorkerMessage::Diagnostics(decoded) = decode_worker_message(&diagnostics).unwrap()
        else {
            panic!("diagnostics message expected");
        };
        assert_eq!(decoded.sensor_clock_us, Some(1_000));
        assert_eq!(decoded.total_events, Some(42));
        assert_eq!(decoded.preview_sequence, Some(9));
        assert!(decoded.preview_paused);
        assert_eq!(decoded.skipped_batches, Some(3));

        let frame = frame_packet(&NativePreviewFrame {
            sequence: 1,
            width: 2,
            height: 1,
            sensor_width: 320,
            sensor_height: 240,
            sensor_clock_us: 77,
            received_at: std::time::Instant::now(),
            pixels: vec![1, 2],
        })
        .expect("frame packet");
        let WorkerMessage::Frame {
            sequence, pixels, ..
        } = decode_worker_message(&frame).unwrap()
        else {
            panic!("frame message expected");
        };
        assert_eq!(sequence, 1);
        assert_eq!(pixels, vec![1, 2]);
    }
}
