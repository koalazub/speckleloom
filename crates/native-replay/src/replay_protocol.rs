pub use capture_protocol_core::{CommandKind, Source, read_packet, wire};

#[path = "../../../src/capture_protocol/replay_wire.rs"]
mod replay_wire;

#[path = "../../../src/diagnostic_category.rs"]
pub mod diagnostic_category;

pub use diagnostic_category::DiagnosticCategory;

use capture_protocol_core::{
    CommonMessage, DeviceDescriptor, FramePacket, ReplayLvdtBatch, decode_replay_lvdt_batch,
    configuration::{self, BiasField, DeviceSensorConfiguration, TransportOptions},
};
#[cfg(test)]
pub use event_filters::replay::PlaybackSelectionError;
pub use event_filters::replay::{
    MAX_PLAYBACK_RATE, MIN_PLAYBACK_RATE, PlaybackSelection, SENSOR_TIME_END_EXCLUSIVE_MAX,
    SensorTimeRange,
};
use event_filters::{FilterCounts, FilterSpec, FilterStageCounts};
use flatbuffers::{FlatBufferBuilder, WIPOffset};
use native_stream_types::NativePreviewFrame;
use replay_wire::{ReplayExportProgressFields, ReplayFilterDecodeError, ReplayReceiptDecodeError};

pub const MAX_CONTROL_QUEUE: usize = 64;
pub const CONFIGURATION_SCHEMA_VERSION: u16 = 1;
pub const INITIAL_CONFIGURATION_REQUEST_ID: u64 = 1;

#[derive(Debug, thiserror::Error)]
pub enum ReplayProtocolError {
    #[error("sensor-time exclusive end exceeds the 2^64 boundary")]
    SensorTimeBoundaryExceeded,
    #[error("device attachment is not a SessionReady packet")]
    DeviceAttachmentPayload,
    #[error("device attachment has no SessionReady payload")]
    DeviceAttachmentReadyMissing,
    #[error("device attachment has no device table")]
    DeviceAttachmentDeviceMissing,
    #[error("device attachment geometry is outside uint16 bounds: {0}")]
    DeviceAttachmentGeometry(#[source] native_stream_types::SensorGeometryError),
    #[error("{context}: {source}")]
    Protocol {
        context: &'static str,
        #[source]
        source: capture_protocol_core::ProtocolError,
    },
    #[error("{context} was rejected: {rejection_context}: {source}")]
    WireRejected {
        context: &'static str,
        rejection_context: &'static str,
        #[source]
        source: capture_protocol_core::ProtocolError,
    },
}

impl From<ReplayProtocolError> for String {
    fn from(error: ReplayProtocolError) -> Self {
        error.to_string()
    }
}

fn join_sensor_time_end(high: u64, low: u64) -> Result<u128, ReplayProtocolError> {
    match replay_wire::join_sensor_time_end(high, low) {
        Ok(value) => Ok(value),
        Err(_) => Err(ReplayProtocolError::SensorTimeBoundaryExceeded),
    }
}

fn split_sensor_time_end(value: u128) -> Result<(u64, u64), ReplayProtocolError> {
    match replay_wire::split_sensor_time_end(value) {
        Ok(value) => Ok(value),
        Err(_) => Err(ReplayProtocolError::SensorTimeBoundaryExceeded),
    }
}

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
        end_us_exclusive: u128,
    },
    SetRange {
        start_us: u64,
        end_us_exclusive: u128,
    },
    SelectRange {
        start_us: u64,
        end_us_exclusive: u128,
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
        end_us_exclusive: u128,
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
pub(crate) enum DecodeErrorCause {
    Protocol(capture_protocol_core::ProtocolError),
    RecordingContext(capture_protocol_core::recording_context::RecordingContextCodecError),
    ReplayFilter(ReplayFilterDecodeError),
    ReplayReceipt(ReplayReceiptDecodeError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeError {
    pub category: DiagnosticCategory,
    pub message: String,
    pub fatal: bool,
    pub(crate) cause: Option<Box<DecodeErrorCause>>,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for DecodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self.cause.as_deref() {
            Some(DecodeErrorCause::Protocol(source)) => Some(source),
            Some(DecodeErrorCause::RecordingContext(source)) => Some(source),
            Some(DecodeErrorCause::ReplayFilter(source)) => Some(source),
            Some(DecodeErrorCause::ReplayReceipt(source)) => Some(source),
            None => None,
        }
    }
}

impl DecodeError {
    fn new(category: DiagnosticCategory, message: impl Into<String>, fatal: bool) -> Self {
        Self {
            category,
            message: message.into(),
            fatal,
            cause: None,
        }
    }

    fn control(message: impl Into<String>) -> Self {
        Self::new(DiagnosticCategory::Control, message, false)
    }

    fn command(message: impl Into<String>) -> Self {
        Self::new(DiagnosticCategory::Command, message, false)
    }

    fn configuration(message: impl Into<String>) -> Self {
        Self::new(DiagnosticCategory::Configuration, message, false)
    }

    fn replay(message: impl Into<String>) -> Self {
        Self::new(DiagnosticCategory::ReplayAnalysis, message, false)
    }

    fn replay_filter(error: ReplayFilterDecodeError) -> Self {
        Self {
            category: DiagnosticCategory::ReplayAnalysis,
            message: replay_filter_decode_message(error),
            fatal: false,
            cause: Some(Box::new(DecodeErrorCause::ReplayFilter(error))),
        }
    }

    fn protocol(message: impl Into<String>) -> Self {
        Self::new(DiagnosticCategory::Protocol, message, true)
    }

    fn protocol_source(
        category: DiagnosticCategory,
        fatal: bool,
        source: capture_protocol_core::ProtocolError,
    ) -> Self {
        Self {
            category,
            message: source.to_string(),
            fatal,
            cause: Some(Box::new(DecodeErrorCause::Protocol(source))),
        }
    }

    fn command_source(
        source: capture_protocol_core::recording_context::RecordingContextCodecError,
    ) -> Self {
        Self {
            category: DiagnosticCategory::Command,
            message: source.to_string(),
            fatal: false,
            cause: Some(Box::new(DecodeErrorCause::RecordingContext(source))),
        }
    }

    fn protocol_filter(error: ReplayFilterDecodeError) -> Self {
        Self {
            category: DiagnosticCategory::Protocol,
            message: replay_filter_decode_message(error),
            fatal: true,
            cause: Some(Box::new(DecodeErrorCause::ReplayFilter(error))),
        }
    }

    fn protocol_receipt(error: ReplayReceiptDecodeError) -> Self {
        Self {
            category: DiagnosticCategory::Protocol,
            message: replay_receipt_decode_message(error),
            fatal: true,
            cause: Some(Box::new(DecodeErrorCause::ReplayReceipt(error))),
        }
    }

    #[cfg(test)]
    pub(crate) fn cause(&self) -> Option<&DecodeErrorCause> {
        self.cause.as_deref()
    }

    pub fn control_input_failure(message: impl Into<String>) -> Self {
        Self::new(DiagnosticCategory::Control, message, true)
    }
}

pub fn decode_control(bytes: &[u8]) -> Result<ControlMessage, DecodeError> {
    let envelope = capture_protocol_core::decode_envelope(bytes).map_err(|source| {
        DecodeError::protocol_source(DiagnosticCategory::Control, false, source)
    })?;
    match envelope.payload_type() {
        wire::Payload::Command => decode_command_envelope(&envelope).map(ControlMessage::Command),
        wire::Payload::ConfigurationState => {
            decode_configuration_envelope(&envelope).map(ControlMessage::Configuration)
        }
        wire::Payload::ReplayAnalysisRequest => {
            decode_replay_envelope(&envelope).map(ControlMessage::Replay)
        }
        wire::Payload::ReplayExportCancelRequest => decode_export_cancel_envelope(&envelope),
        other => Err(DecodeError::control(format!(
            "unsupported control payload {}",
            other.variant_name().unwrap_or("unknown")
        ))),
    }
}

fn decode_command_envelope(envelope: &wire::Envelope<'_>) -> Result<Command, DecodeError> {
    let command = envelope
        .payload_as_command()
        .ok_or_else(|| DecodeError::command("missing command payload"))?;
    let recording_context = capture_protocol_core::recording_context::command_context(command)
        .map_err(DecodeError::command_source)?;
    Ok(Command {
        kind: CommandKind::from_wire(command.kind())
            .ok_or_else(|| DecodeError::command("unknown command kind"))?,
        path: match command.path() {
            Some(path) => path.to_owned(),
            None => String::new(),
        },
        accumulation_ms: command.accumulation_ms(),
        recording_context,
    })
}

fn decode_configuration_envelope(
    envelope: &wire::Envelope<'_>,
) -> Result<DisplayConfigurationRequest, DecodeError> {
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
    Ok(DisplayConfigurationRequest {
        session_generation: state.session_generation(),
        request_id: state.request_id(),
        acknowledged_request_id: state.acknowledged_request_id(),
        visualization: decode_visualization(visualization)?,
        runtime_state_unchanged: configuration_runtime_state_unchanged(&state),
    })
}

fn decode_replay_envelope(envelope: &wire::Envelope<'_>) -> Result<ReplayCommand, DecodeError> {
    let request = envelope
        .payload_as_replay_analysis_request()
        .ok_or_else(|| DecodeError::replay("missing replay request payload"))?;
    if request.generation() == 0 || request.request_id() == 0 {
        return Err(DecodeError::replay(
            "replay request generation or request id is zero",
        ));
    }
    let range_end_us_exclusive = join_sensor_time_end(
        request.range_end_us_exclusive_hi(),
        request.range_end_us_exclusive_lo(),
    )
    .map_err(DecodeError::replay)?;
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
    let operation = decode_replay_operation(
        request.operation(),
        &request,
        filters,
        range_end_us_exclusive,
    )?;
    Ok(ReplayCommand {
        generation: request.generation(),
        request_id: request.request_id(),
        source_generation: request.source_generation(),
        input_path: request.input_path().map(str::to_owned),
        operation,
    })
}

fn decode_export_cancel_envelope(
    envelope: &wire::Envelope<'_>,
) -> Result<ControlMessage, DecodeError> {
    let cancel = envelope
        .payload_as_replay_export_cancel_request()
        .ok_or_else(|| DecodeError::replay("missing export cancel payload"))?;
    Ok(ControlMessage::ExportCancel {
        generation: cancel.generation(),
        request_id: cancel.export_request_id(),
    })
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
        category: DiagnosticCategory,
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
    ReplayLvdt(ReplayLvdtBatch),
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
    pub end_sensor_time_us_exclusive: u128,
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
    let envelope = capture_protocol_core::decode_envelope(bytes).map_err(|source| {
        DecodeError::protocol_source(DiagnosticCategory::Protocol, true, source)
    })?;
    match envelope.payload_type() {
        wire::Payload::ReplayAnalysisReady => decode_replay_ready(&envelope),
        wire::Payload::ReplayAnalysisResult => decode_replay_result(&envelope),
        wire::Payload::ReplayAnalysisProgressEvent => decode_replay_progress(&envelope),
        wire::Payload::ReplayLvdtBatch => decode_replay_lvdt(&envelope),
        _ => capture_protocol_core::decode_size_prefixed(bytes, &mut 0)
            .map(WorkerMessage::from)
            .map_err(|source| {
                DecodeError::protocol_source(DiagnosticCategory::Protocol, true, source)
            }),
    }
}

fn decode_replay_lvdt(envelope: &wire::Envelope<'_>) -> Result<WorkerMessage, DecodeError> {
    let batch = envelope
        .payload_as_replay_lvdt_batch()
        .ok_or_else(|| DecodeError::protocol("missing ReplayLvdtBatch payload"))?;
    decode_replay_lvdt_batch(batch)
        .map(WorkerMessage::ReplayLvdt)
        .map_err(|source| {
            DecodeError::protocol_source(DiagnosticCategory::Protocol, true, source)
        })
}

fn decode_replay_ready(envelope: &wire::Envelope<'_>) -> Result<WorkerMessage, DecodeError> {
    let ready = envelope
        .payload_as_replay_analysis_ready()
        .ok_or_else(|| DecodeError::protocol("missing ReplayAnalysisReady payload"))?;
    let snapshot = ready
        .snapshot()
        .ok_or_else(|| DecodeError::protocol("missing replay snapshot"))?;
    Ok(WorkerMessage::ReplayReady {
        generation: ready.generation(),
        snapshot: decode_snapshot(snapshot)?,
    })
}

fn decode_replay_result(envelope: &wire::Envelope<'_>) -> Result<WorkerMessage, DecodeError> {
    let result = envelope
        .payload_as_replay_analysis_result()
        .ok_or_else(|| DecodeError::protocol("missing ReplayAnalysisResult payload"))?;
    let outcome =
        replay_wire::ReplayAnalysisOutcomeKind::from_wire(result.outcome()).map_err(|error| {
            DecodeError::protocol(format!(
                "unknown replay-analysis outcome {} discriminant {}",
                error.enum_name, error.raw
            ))
        })?;
    Ok(WorkerMessage::ReplayResult {
        generation: result.generation(),
        request_id: result.request_id(),
        outcome: outcome.to_wire(),
        temporal_state_reset: result.temporal_state_reset(),
        message: result.message().map(str::to_owned),
        snapshot: result.snapshot().map(decode_snapshot).transpose()?,
        receipt: result.receipt().map(decode_export_receipt).transpose()?,
    })
}

fn decode_replay_progress(envelope: &wire::Envelope<'_>) -> Result<WorkerMessage, DecodeError> {
    let event = envelope
        .payload_as_replay_analysis_progress_event()
        .ok_or_else(|| DecodeError::protocol("missing ReplayAnalysisProgressEvent payload"))?;
    let progress = event
        .progress()
        .ok_or_else(|| DecodeError::protocol("missing clip export progress"))?;
    let progress = ReplayExportProgressFields::from_wire(progress);
    Ok(WorkerMessage::ReplayProgress {
        generation: event.generation(),
        request_id: event.request_id(),
        progress: DecodedExportProgress {
            input_events: progress.input_events,
            input_triggers: progress.input_triggers,
            selected_events: progress.selected_events,
            selected_triggers: progress.selected_triggers,
            decoded_sensor_bytes: progress.decoded_sensor_bytes,
            output_payload_bytes: progress.output_payload_bytes,
        },
    })
}

fn replay_receipt_decode_message(error: ReplayReceiptDecodeError) -> String {
    match error {
        ReplayReceiptDecodeError::InputIdentity => {
            "clip receipt is missing its input identity".to_owned()
        }
        ReplayReceiptDecodeError::InputPath => "clip receipt is missing its input path".to_owned(),
        ReplayReceiptDecodeError::OutputPath => {
            "clip receipt is missing its output path".to_owned()
        }
        ReplayReceiptDecodeError::UnknownClipMode(error) => format!(
            "clip receipt has unknown clip mode {} discriminant {}",
            error.enum_name, error.raw
        ),
    }
}

fn decode_export_receipt(value: wire::ClipExportReceipt<'_>) -> Result<ExportReceipt, DecodeError> {
    let fields =
        replay_wire::decode_replay_receipt(value).map_err(DecodeError::protocol_receipt)?;
    let end_sensor_time_us_exclusive = join_sensor_time_end(
        fields.end_sensor_time_us_exclusive_hi,
        fields.end_sensor_time_us_exclusive_lo,
    )
    .map_err(DecodeError::protocol)?;
    if end_sensor_time_us_exclusive <= u128::from(fields.start_sensor_time_us) {
        return Err(DecodeError::protocol(
            "clip receipt has an empty sensor-time range",
        ));
    }
    Ok(ExportReceipt {
        input_path: fields.input_path,
        input_device: fields.input_device,
        input_inode: fields.input_inode,
        input_size_bytes: fields.input_size_bytes,
        input_modified_ns: fields.input_modified_ns,
        input_capture_id: fields.input_capture_id,
        output_path: fields.output_path,
        start_sensor_time_us: fields.start_sensor_time_us,
        end_sensor_time_us_exclusive,
        clip_type: fields.clip_type.to_wire(),
        events_written: fields.events_written,
        triggers_written: fields.triggers_written,
        decoded_sensor_bytes: fields.decoded_sensor_bytes,
        output_payload_bytes: fields.output_payload_bytes,
        output_file_bytes: fields.output_file_bytes,
        applied_filters_json: fields.applied_filters_json,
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
            CommonMessage::Error { category, message } => Self::Error {
                category: DiagnosticCategory::from_wire(&category),
                message,
            },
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
                category: DiagnosticCategory::Control,
                message: "worker received a command instead of a worker message".to_owned(),
            },
            other => Self::Error {
                category: DiagnosticCategory::Control,
                message: format!("unsupported worker payload {other:?}"),
            },
        }
    }
}

fn replay_filter_decode_message(error: ReplayFilterDecodeError) -> String {
    match error {
        ReplayFilterDecodeError::UnknownKind(error) => format!(
            "unknown replay filter kind {} discriminant {}",
            error.enum_name, error.raw
        ),
        ReplayFilterDecodeError::EndExceedsSensorBoundary => {
            "temporal range end exceeds the 2^64 sensor boundary".to_owned()
        }
        ReplayFilterDecodeError::ChainTooLong => {
            "replay snapshot filter chain exceeds five stages".to_owned()
        }
    }
}

fn decode_filter(value: wire::ReplayFilterSpec<'_>) -> Result<FilterSpec, DecodeError> {
    replay_wire::decode_replay_filter(value).map_err(DecodeError::replay_filter)
}

fn decode_filter_counts(value: wire::ReplayFilterCounts<'_>) -> Result<FilterCounts, DecodeError> {
    let fields =
        replay_wire::decode_replay_filter_counts(value).map_err(DecodeError::protocol_filter)?;
    Ok(FilterCounts {
        input_count: fields.input_count,
        retained_count: fields.retained_count,
        stages: fields
            .stages
            .into_iter()
            .map(|stage| FilterStageCounts {
                kind: stage.kind,
                input_count: stage.input_count,
                retained_count: stage.retained_count,
            })
            .collect(),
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
                    kind: replay_wire::filter_kind_to_wire(stage.kind),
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
) -> Result<Vec<FilterSpec>, DecodeError> {
    replay_wire::decode_replay_filter_chain(values).map_err(DecodeError::protocol_filter)
}

fn decode_snapshot(
    snapshot: wire::ReplayAnalysisSnapshot<'_>,
) -> Result<DecodedReplaySnapshot, DecodeError> {
    let timeline = snapshot
        .timeline()
        .ok_or_else(|| DecodeError::protocol("missing replay timeline"))?;
    let timeline = replay_wire::decode_replay_timeline(timeline);
    let activity_bins = timeline.activity_on.len();
    if timeline.activity_off.len() != activity_bins {
        return Err(DecodeError::protocol("replay activity vectors disagree"));
    }
    if activity_bins > 256 {
        return Err(DecodeError::protocol("replay activity exceeds 256 bins"));
    }
    let out_point_us_exclusive = if timeline.has_out_point {
        Some(
            join_sensor_time_end(
                timeline.out_point_us_exclusive_hi,
                timeline.out_point_us_exclusive_lo,
            )
            .map_err(DecodeError::protocol)?,
        )
    } else {
        None
    };
    let playback = PlaybackSelection::from_endpoints(timeline.in_point_us, out_point_us_exclusive)
        .map_err(|error| {
            DecodeError::protocol(format!("mismatched replay in and out points: {error}"))
        })?;
    Ok(DecodedReplaySnapshot {
        source_path: timeline
            .source_path
            .ok_or_else(|| DecodeError::protocol("replay timeline has no source path"))?,
        start_us: timeline.start_us,
        end_us_inclusive: timeline.end_us_inclusive,
        cursor_us: timeline.cursor_us,
        playing: timeline.playing,
        playback_loop: timeline.playback_loop,
        previous_step_target_us: timeline.previous_step_target_us,
        next_step_target_us: timeline.next_step_target_us,
        width: timeline.width,
        height: timeline.height,
        rate: timeline.rate,
        playback,
        filters: decode_filter_chain(snapshot.filters())?,
        filters_bypassed: snapshot.filters_bypassed(),
        filter_counts: snapshot
            .filter_counts()
            .map(decode_filter_counts)
            .transpose()?,
        activity_on: timeline.activity_on,
        activity_off: timeline.activity_off,
        activity_bins,
    })
}

fn decode_visualization(
    value: wire::VisualizationSettings<'_>,
) -> Result<VisualizationSettings, DecodeError> {
    let sampling_policy = wire::VisualizationSamplingPolicy::try_from(value.sampling_policy())
        .map_err(|error| {
            DecodeError::configuration(format!(
                "unknown visualization sampling policy {}",
                error.raw
            ))
        })?;
    let display_mode = wire::DisplayMode::try_from(value.display_mode()).map_err(|error| {
        DecodeError::configuration(format!("unknown visualization display mode {}", error.raw))
    })?;
    let display_preset =
        wire::DisplayPreset::try_from(value.display_preset()).map_err(|error| {
            DecodeError::configuration(format!(
                "unknown visualization display preset {}",
                error.raw
            ))
        })?;
    if !(1..=240).contains(&value.target_fps())
        || !(1..=10_000).contains(&value.accumulation_ms())
        || sampling_policy != wire::VisualizationSamplingPolicy::ReplaceLatest
    {
        return Err(DecodeError::configuration(
            "visualization settings are outside replay bounds",
        ));
    }
    Ok(VisualizationSettings {
        target_fps: value.target_fps(),
        accumulation_ms: value.accumulation_ms(),
        sampling_policy,
        display_mode,
        display_preset,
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
    let defaults = DeviceSensorConfiguration::default();
    let Some(requested) = state.requested() else {
        return false;
    };
    let Some(biases) = requested.biases() else {
        return false;
    };
    if !BiasField::ALL
        .into_iter()
        .all(|field| field.wire_value(&biases) == field.value(&defaults.biases))
        || requested.mask_intersection_only() != defaults.mask_intersection_only
        || requested.enable_external_trigger() != defaults.enable_external_trigger
        || requested.clock() != defaults.clock
        || requested.rate_limiter().is_some() != defaults.rate_limiter.is_some()
        || requested.enable_output() != defaults.enable_output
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
    if x_mask.len() != defaults.x_mask.len()
        || y_mask.len() != defaults.y_mask.len()
        || pixel_mask.len() != defaults.pixel_mask.len()
        || x_mask
            .iter()
            .zip(&defaults.x_mask)
            .any(|(wire, default)| wire != *default)
        || y_mask
            .iter()
            .zip(&defaults.y_mask)
            .any(|(wire, default)| wire != *default)
        || pixel_mask
            .iter()
            .zip(&defaults.pixel_mask)
            .any(|(wire, default)| wire != *default)
    {
        return false;
    }
    let transport_defaults = TransportOptions::DEFAULT;
    let Some(transport) = state.transport() else {
        return false;
    };
    if transport.raw() != transport_defaults.raw
        || transport.iterator_timeout_seconds_present()
            != transport_defaults.iterator_timeout_seconds.is_some()
        || transport.serial_selector().is_some() != transport_defaults.serial_selector.is_some()
        || transport.address_selector().is_some() != transport_defaults.address_selector.is_some()
        || transport.iterator_maximum_raw_packets()
            != transport_defaults.iterator_maximum_raw_packets
    {
        return false;
    }
    let Some(ring) = transport.ring() else {
        return false;
    };
    if ring.buffer_length() != transport_defaults.ring.buffer_length
        || ring.ring_length() != transport_defaults.ring.ring_length
        || ring.parallel_submissions() != transport_defaults.ring.parallel_submissions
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
    range_end_us_exclusive: u128,
) -> Result<ReplayOperation, DecodeError> {
    let operation = replay_wire::ReplayOperationKind::from_wire(operation).map_err(|error| {
        DecodeError::replay(format!(
            "unknown replay operation {} discriminant {}",
            error.enum_name, error.raw
        ))
    })?;
    let preserve_original_events = request.preserve_original_events();
    Ok(match operation {
        replay_wire::ReplayOperationKind::SetPlayback => ReplayOperation::SetPlayback {
            playing: request.playing(),
        },
        replay_wire::ReplayOperationKind::Seek => ReplayOperation::Seek {
            sensor_time_us: request.sensor_time_us(),
        },
        replay_wire::ReplayOperationKind::StepBackward => ReplayOperation::StepBackward {
            from_sensor_time_us: request.from_sensor_time_us(),
            to_sensor_time_us: request.to_sensor_time_us(),
        },
        replay_wire::ReplayOperationKind::StepForward => ReplayOperation::StepForward {
            from_sensor_time_us: request.from_sensor_time_us(),
            to_sensor_time_us: request.to_sensor_time_us(),
        },
        replay_wire::ReplayOperationKind::SetInPoint => ReplayOperation::SetInPoint {
            sensor_time_us: request.sensor_time_us(),
        },
        replay_wire::ReplayOperationKind::SetOutPoint => ReplayOperation::SetOutPoint {
            end_us_exclusive: range_end_us_exclusive,
        },
        replay_wire::ReplayOperationKind::SetRange => ReplayOperation::SetRange {
            start_us: request.range_start_us(),
            end_us_exclusive: range_end_us_exclusive,
        },
        replay_wire::ReplayOperationKind::SelectRange => ReplayOperation::SelectRange {
            start_us: request.range_start_us(),
            end_us_exclusive: range_end_us_exclusive,
        },
        replay_wire::ReplayOperationKind::SetFilters => ReplayOperation::SetFilters {
            filters,
            preserve_original_events,
        },
        replay_wire::ReplayOperationKind::SetBypass => ReplayOperation::SetBypass {
            bypassed: request.bypassed(),
            preserve_original_events,
        },
        replay_wire::ReplayOperationKind::ResetFilters => ReplayOperation::ResetFilters {
            preserve_original_events,
        },
        replay_wire::ReplayOperationKind::ExportClip => ReplayOperation::ExportClip {
            start_us: request.range_start_us(),
            end_us_exclusive: range_end_us_exclusive,
            clip_mode: request.clip_mode(),
            output_path: request.output_path().map(str::to_owned),
            filters,
        },
        replay_wire::ReplayOperationKind::SetRate => ReplayOperation::SetRate {
            rate: request.rate(),
        },
        replay_wire::ReplayOperationKind::RelocateSource => ReplayOperation::RelocateSource,
        replay_wire::ReplayOperationKind::SetPlaybackLoop => ReplayOperation::SetPlaybackLoop {
            enabled: request.playing(),
        },
    })
}

pub fn decode_device_attachment(bytes: &[u8]) -> Result<DeviceInfo, ReplayProtocolError> {
    let envelope = capture_protocol_core::decode_envelope(bytes).map_err(|source| {
        ReplayProtocolError::Protocol {
            context: "device attachment decode",
            source,
        }
    })?;
    if envelope.payload_type() != wire::Payload::SessionReady {
        return Err(ReplayProtocolError::DeviceAttachmentPayload);
    }
    let ready = envelope
        .payload_as_session_ready()
        .ok_or(ReplayProtocolError::DeviceAttachmentReadyMissing)?;
    let device = ready
        .device()
        .ok_or(ReplayProtocolError::DeviceAttachmentDeviceMissing)?;
    let geometry = native_stream_types::SensorGeometry::new_bounded(
        device.width(),
        device.height(),
        native_stream_types::UINT16_SENSOR_BOUNDS,
    )
    .map_err(ReplayProtocolError::DeviceAttachmentGeometry)?;
    Ok(DeviceInfo {
        name: match device.name() {
            Some(name) => name.to_owned(),
            None => "Unknown model".to_owned(),
        },
        serial: match device.serial() {
            Some(serial) => serial.to_owned(),
            None => "Unknown serial".to_owned(),
        },
        width: geometry.width(),
        height: geometry.height(),
    })
}

fn finish_packet(
    builder: &mut FlatBufferBuilder<'_>,
    payload_type: wire::Payload,
    payload: WIPOffset<flatbuffers::UnionWIPOffset>,
) -> Result<Vec<u8>, ReplayProtocolError> {
    match replay_wire::encode_replay_packet(builder, payload_type, payload, "protocol packet") {
        Ok(packet) => Ok(packet),
        Err(error) => Err(ReplayProtocolError::WireRejected {
            context: "replay protocol packet",
            rejection_context: error.rejection_context,
            source: error.source,
        }),
    }
}

pub fn session_ready(
    device: Option<&DeviceInfo>,
    sensor_clock_us: u64,
) -> Result<Vec<u8>, ReplayProtocolError> {
    session_ready_for(Source::Replay, device, sensor_clock_us)
}

pub fn session_ready_for(
    source: Source,
    device: Option<&DeviceInfo>,
    sensor_clock_us: u64,
) -> Result<Vec<u8>, ReplayProtocolError> {
    let descriptor = device.map(|device| DeviceDescriptor {
        name: device.name.clone(),
        serial: device.serial.clone(),
        width: device.width,
        height: device.height,
        error: None,
    });
    capture_protocol_core::encode_session_ready(source, descriptor.as_ref(), sensor_clock_us)
        .map_err(|source| ReplayProtocolError::Protocol {
            context: "session ready",
            source,
        })
}

pub fn session_error(
    category: DiagnosticCategory,
    message: &str,
) -> Result<Vec<u8>, ReplayProtocolError> {
    capture_protocol_core::encode_session_error(
        category.as_str(),
        &capture_protocol_core::bounded_text(message, 8192),
    )
    .map_err(|source| ReplayProtocolError::Protocol {
        context: "session error",
        source,
    })
}

pub fn session_finished(
    total_events: u64,
    elapsed_seconds: f64,
    error: Option<&str>,
) -> Result<Vec<u8>, ReplayProtocolError> {
    capture_protocol_core::encode_session_finished(
        total_events,
        elapsed_seconds,
        error
            .map(|message| capture_protocol_core::bounded_text(message, 8192))
            .as_deref(),
    )
    .map_err(|source| ReplayProtocolError::Protocol {
        context: "session finished",
        source,
    })
}

pub fn frame_packet(frame: &NativePreviewFrame) -> Result<Vec<u8>, ReplayProtocolError> {
    capture_protocol_core::encode_frame_packet(&FramePacket {
        sequence: frame.sequence,
        width: frame.width,
        height: frame.height,
        sensor_width: frame.sensor_width,
        sensor_height: frame.sensor_height,
        sensor_clock_us: frame.sensor_clock_us,
        pixels: &frame.pixels,
    })
    .map_err(|source| ReplayProtocolError::Protocol {
        context: "preview frame",
        source,
    })
}

#[derive(Clone, Debug)]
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
    pub representative_window: Option<capture_protocol_core::RepresentativeEventWindowReport>,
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
    pub error_category: Option<&'a str>,
    pub outcome: wire::RecordingOutcome,
}

pub fn diagnostics_packet(value: &ReplayDiagnostics) -> Result<Vec<u8>, ReplayProtocolError> {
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
            error_category: None,
            outcome: wire::RecordingOutcome::Unknown,
        },
    )
}

pub fn diagnostics_packet_with_recording(
    value: &ReplayDiagnostics,
    recording: RecordingDiagnosticsView<'_>,
) -> Result<Vec<u8>, ReplayProtocolError> {
    capture_protocol_core::encode_diagnostics(&capture_protocol_core::DiagnosticsReport {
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
            representative_window: value.representative_window.clone(),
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
            error_category: recording.error_category.map(str::to_owned),
            outcome: recording.outcome,
            raw_evidence: capture_protocol_core::RawEvidenceReport {
                phase: wire::RawEvidencePhase::Idle,
                path: None,
                bytes_written: 0,
                blocks_written: 0,
                blocks_admitted: 0,
                finalized: false,
                error: None,
                error_category: None,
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
                error_category: recording.error_category.map(str::to_owned),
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
    })
    .map_err(|source| ReplayProtocolError::Protocol {
        context: "diagnostics",
        source,
    })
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

impl ConfigurationOutcome {
    const fn apply_status(self) -> wire::ApplyStatus {
        match self {
            Self::Rejected => wire::ApplyStatus::Rejected,
            Self::Initial | Self::Applied => wire::ApplyStatus::NotRequested,
        }
    }

    const fn acknowledged_request_id(self, request_id: u64) -> u64 {
        match self {
            Self::Applied => request_id,
            Self::Initial | Self::Rejected => 0,
        }
    }
}

pub fn configuration_state_packet(
    value: &ConfigurationStatePacket,
) -> Result<Vec<u8>, ReplayProtocolError> {
    encode_configuration_state_packet(
        value.session_generation,
        value.request_id,
        value.outcome,
        value.visualization,
        value.error,
    )
}

fn encode_configuration_state_packet(
    session_generation: u64,
    request_id: u64,
    outcome: ConfigurationOutcome,
    visualization: VisualizationSettings,
    error: Option<&str>,
) -> Result<Vec<u8>, ReplayProtocolError> {
    let mut builder = FlatBufferBuilder::new();
    let state = build_configuration_state(
        &mut builder,
        session_generation,
        request_id,
        outcome,
        visualization,
        error,
    );
    finish_packet(
        &mut builder,
        wire::Payload::ConfigurationState,
        state.as_union_value(),
    )
}

fn build_configuration_state<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    session_generation: u64,
    request_id: u64,
    outcome: ConfigurationOutcome,
    visualization: VisualizationSettings,
    error: Option<&str>,
) -> WIPOffset<wire::ConfigurationState<'a>> {
    let requested = default_sensor_configuration(builder);
    let transport = default_transport(builder);
    let visualization = encode_visualization_settings(builder, visualization);
    let recording = wire::RecordingState::create(
        builder,
        &wire::RecordingStateArgs {
            phase: wire::RecordingPhase::Idle.into(),
            output_path: None,
            session_generation,
            sensor_configuration_policy: wire::SensorConfigurationPolicy::FreezeDuringRecording
                .into(),
        },
    );
    let error = error.map(|error| builder.create_string(error));
    wire::ConfigurationState::create(
        builder,
        &wire::ConfigurationStateArgs {
            model: wire::DeviceModel::PropheseeEvk4.into(),
            configuration_schema_version: CONFIGURATION_SCHEMA_VERSION,
            session_generation,
            request_id,
            requested: Some(requested),
            current: None,
            current_origin: wire::ValueOrigin::Unknown.into(),
            applied: None,
            applied_origin: wire::ValueOrigin::Unknown.into(),
            apply_status: outcome.apply_status().into(),
            readback_mode: wire::ReadbackMode::Unavailable.into(),
            acknowledged_request_id: outcome.acknowledged_request_id(request_id),
            transport: Some(transport),
            visualization: Some(visualization),
            recording: Some(recording),
            error,
        },
    )
}

fn encode_visualization_settings<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    visualization: VisualizationSettings,
) -> WIPOffset<wire::VisualizationSettings<'a>> {
    wire::VisualizationSettings::create(
        builder,
        &wire::VisualizationSettingsArgs {
            target_fps: visualization.target_fps,
            accumulation_ms: visualization.accumulation_ms,
            sampling_policy: visualization.sampling_policy.into(),
            display_mode: visualization.display_mode.into(),
            display_preset: visualization.display_preset.into(),
        },
    )
}

fn default_sensor_configuration<'a>(
    builder: &mut FlatBufferBuilder<'a>,
) -> WIPOffset<wire::DeviceSensorConfiguration<'a>> {
    let defaults = DeviceSensorConfiguration::default();
    let biases = configuration::encode_biases(builder, &defaults.biases);
    let x_mask = builder.create_vector(&defaults.x_mask);
    let y_mask = builder.create_vector(&defaults.y_mask);
    let pixel_mask = builder.create_vector(&defaults.pixel_mask);
    wire::DeviceSensorConfiguration::create(
        builder,
        &wire::DeviceSensorConfigurationArgs {
            biases: Some(biases),
            x_mask: Some(x_mask),
            y_mask: Some(y_mask),
            pixel_mask: Some(pixel_mask),
            mask_intersection_only: defaults.mask_intersection_only,
            enable_external_trigger: defaults.enable_external_trigger,
            clock: defaults.clock.into(),
            rate_limiter: None,
            enable_output: defaults.enable_output,
        },
    )
}

fn default_transport<'a>(
    builder: &mut FlatBufferBuilder<'a>,
) -> WIPOffset<wire::TransportOptions<'a>> {
    let defaults = TransportOptions::DEFAULT;
    let ring = defaults.ring;
    let ring = wire::RingConfiguration::create(
        builder,
        &wire::RingConfigurationArgs {
            buffer_length: ring.buffer_length,
            ring_length: ring.ring_length,
            parallel_submissions: ring.parallel_submissions,
        },
    );
    wire::TransportOptions::create(
        builder,
        &wire::TransportOptionsArgs {
            iterator_timeout_seconds_present: defaults.iterator_timeout_seconds.is_some(),
            iterator_timeout_seconds: defaults.iterator_timeout_seconds.unwrap_or(0.0),
            raw: defaults.raw,
            serial_selector: None,
            address_selector: None,
            ring: Some(ring),
            iterator_maximum_raw_packets: defaults.iterator_maximum_raw_packets,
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

pub fn replay_ready(
    generation: u64,
    snapshot: &ReplaySnapshot<'_>,
) -> Result<Vec<u8>, ReplayProtocolError> {
    let mut builder = FlatBufferBuilder::new();
    let snapshot = encode_snapshot(&mut builder, snapshot)?;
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
) -> Result<Vec<u8>, ReplayProtocolError> {
    let mut builder = FlatBufferBuilder::new();
    let snapshot = snapshot
        .map(|snapshot| encode_snapshot(&mut builder, snapshot))
        .transpose()?;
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
) -> Result<Vec<u8>, ReplayProtocolError> {
    let mut builder = FlatBufferBuilder::new();
    let receipt = receipt
        .map(|receipt| encode_export_receipt(&mut builder, receipt))
        .transpose()?;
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
) -> Result<WIPOffset<wire::ClipExportReceipt<'a>>, ReplayProtocolError> {
    let (end_hi, end_lo) = split_sensor_time_end(receipt.end_sensor_time_us_exclusive)?;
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
    Ok(wire::ClipExportReceipt::create(
        builder,
        &wire::ClipExportReceiptArgs {
            input_identity: Some(identity),
            output_path: Some(output_path),
            start_sensor_time_us: receipt.start_sensor_time_us,
            end_sensor_time_us_exclusive_hi: end_hi,
            end_sensor_time_us_exclusive_lo: end_lo,
            clip_type: receipt.clip_type,
            events_written: receipt.events_written,
            triggers_written: receipt.triggers_written,
            decoded_sensor_bytes: receipt.decoded_sensor_bytes,
            output_payload_bytes: receipt.output_payload_bytes,
            output_file_bytes: receipt.output_file_bytes,
            applied_filters_json: Some(filters),
        },
    ))
}

pub fn export_progress_packet(
    generation: u64,
    request_id: u64,
    progress: &ExportProgress,
) -> Result<Vec<u8>, ReplayProtocolError> {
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
) -> Result<WIPOffset<wire::ReplayAnalysisSnapshot<'a>>, ReplayProtocolError> {
    let (out_point_hi, out_point_lo) = match snapshot.playback.out_point_us_exclusive() {
        Some(value) => split_sensor_time_end(value)?,
        None => (0, 0),
    };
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
            in_point_us: snapshot.playback.in_point_us().unwrap_or_default(),
            has_out_point: snapshot.playback.out_point_us_exclusive().is_some(),
            out_point_us_exclusive_hi: out_point_hi,
            out_point_us_exclusive_lo: out_point_lo,
            has_previous_step_target: snapshot.previous_step_target_us.is_some(),
            previous_step_target_us: snapshot.previous_step_target_us.unwrap_or_default(),
            has_next_step_target: snapshot.next_step_target_us.is_some(),
            next_step_target_us: snapshot.next_step_target_us.unwrap_or_default(),
            width: snapshot.width,
            height: snapshot.height,
            rate: snapshot.rate,
            activity_on: Some(activity_on),
            activity_off: Some(activity_off),
            playback_loop: snapshot.playback_loop,
        },
    );
    let filters = replay_wire::encode_replay_filter_vector(builder, snapshot.filters);
    let filter_counts = snapshot
        .filter_counts
        .map(|counts| encode_filter_counts(builder, counts));
    Ok(wire::ReplayAnalysisSnapshot::create(
        builder,
        &wire::ReplayAnalysisSnapshotArgs {
            timeline: Some(timeline),
            filters: Some(filters),
            filters_bypassed: snapshot.filters_bypassed,
            filter_counts,
        },
    ))
}

pub fn encode_command(kind: wire::CommandKind) -> Result<Vec<u8>, ReplayProtocolError> {
    encode_command_with_path(kind, "", 0)
}

pub fn encode_command_with_path(
    kind: wire::CommandKind,
    path: &str,
    accumulation_ms: u32,
) -> Result<Vec<u8>, ReplayProtocolError> {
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
    finish_packet(
        &mut builder,
        wire::Payload::Command,
        command.as_union_value(),
    )
}

pub fn encode_display_request(
    session_generation: u64,
    request_id: u64,
    visualization: VisualizationSettings,
) -> Result<Vec<u8>, ReplayProtocolError> {
    let mut builder = FlatBufferBuilder::new();
    let state = build_configuration_state(
        &mut builder,
        session_generation,
        request_id,
        ConfigurationOutcome::Initial,
        visualization,
        None,
    );
    finish_packet(
        &mut builder,
        wire::Payload::ConfigurationState,
        state.as_union_value(),
    )
}

pub fn encode_export_cancel(
    generation: u64,
    request_id: u64,
) -> Result<Vec<u8>, ReplayProtocolError> {
    let mut builder = FlatBufferBuilder::new();
    let payload = wire::ReplayExportCancelRequest::create(
        &mut builder,
        &wire::ReplayExportCancelRequestArgs {
            generation,
            export_request_id: request_id,
        },
    );
    finish_packet(
        &mut builder,
        wire::Payload::ReplayExportCancelRequest,
        payload.as_union_value(),
    )
}

pub fn encode_replay_command(command: &ReplayCommand) -> Result<Vec<u8>, ReplayProtocolError> {
    let mut builder = FlatBufferBuilder::new();
    let input_path = builder.create_string(command.input_path.as_deref().unwrap_or_default());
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
            args.range_end_us_exclusive_hi = (*end_us_exclusive >> 64) as u64;
            args.range_end_us_exclusive_lo = *end_us_exclusive as u64;
        }
        ReplayOperation::SetRange {
            start_us,
            end_us_exclusive,
        } => {
            args.operation = wire::ReplayOperationKind::SetRange;
            args.range_start_us = *start_us;
            args.range_end_us_exclusive_hi = (*end_us_exclusive >> 64) as u64;
            args.range_end_us_exclusive_lo = *end_us_exclusive as u64;
        }
        ReplayOperation::SelectRange {
            start_us,
            end_us_exclusive,
        } => {
            args.operation = wire::ReplayOperationKind::SelectRange;
            args.range_start_us = *start_us;
            args.range_end_us_exclusive_hi = (*end_us_exclusive >> 64) as u64;
            args.range_end_us_exclusive_lo = *end_us_exclusive as u64;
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
            args.range_end_us_exclusive_hi = (*end_us_exclusive >> 64) as u64;
            args.range_end_us_exclusive_lo = *end_us_exclusive as u64;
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
    finish_packet(
        &mut builder,
        wire::Payload::ReplayAnalysisRequest,
        payload.as_union_value(),
    )
}

fn encode_filter_chain<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    filters: &[FilterSpec],
) -> WIPOffset<flatbuffers::Vector<'a, flatbuffers::ForwardsUOffset<wire::ReplayFilterSpec<'a>>>> {
    replay_wire::encode_replay_filter_vector(builder, filters)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_success<T>(
        result: Result<T, DecodeError>,
        context: &str,
    ) -> Result<T, Box<dyn std::error::Error>> {
        match result {
            Ok(value) => Ok(value),
            Err(error) => Err(std::io::Error::other(format!("{context}: {error:?}")).into()),
        }
    }

    fn decode_failure<T>(
        result: Result<T, DecodeError>,
        context: &str,
    ) -> Result<DecodeError, Box<dyn std::error::Error>> {
        match result {
            Ok(_) => {
                Err(std::io::Error::other(format!("{context}: expected decode failure")).into())
            }
            Err(error) => Ok(error),
        }
    }

    #[test]
    fn replay_snapshot_round_trips_all_filters_and_counts() -> Result<(), Box<dyn std::error::Error>>
    {
        let filters = vec![
            FilterSpec::TemporalRange {
                start_us: 10,
                end_us_exclusive: 1_000,
            },
            FilterSpec::SpatialRoi {
                x_min: 1,
                y_min: 2,
                x_max_exclusive: 30,
                y_max_exclusive: 40,
            },
            FilterSpec::Polarity {
                include_on: true,
                include_off: false,
            },
            FilterSpec::PerPixelRefractory { refractory_us: 25 },
            FilterSpec::SpatiotemporalNeighbor {
                time_window_us: 50,
                radius_px: 2,
                min_neighbors: 8,
            },
        ];
        let counts = FilterCounts {
            input_count: 100,
            retained_count: 40,
            stages: vec![
                event_filters::FilterStageCounts {
                    kind: event_filters::FilterKind::TemporalRange,
                    input_count: 100,
                    retained_count: 60,
                },
                event_filters::FilterStageCounts {
                    kind: event_filters::FilterKind::Polarity,
                    input_count: 60,
                    retained_count: 40,
                },
            ],
        };
        let snapshot = ReplaySnapshot {
            source_path: "/recordings/source.mcap",
            start_us: 0,
            end_us_inclusive: 2_000,
            cursor_us: 500,
            playing: true,
            playback_loop: true,
            previous_step_target_us: Some(400),
            next_step_target_us: Some(600),
            width: 320,
            height: 240,
            rate: 1.5,
            playback: PlaybackSelection::Committed(SensorTimeRange::new(100, 1_900)?),
            filters: &filters,
            filters_bypassed: false,
            filter_counts: Some(&counts),
            activity_on: &[1, 2, 3],
            activity_off: &[3, 2, 1],
        };
        let packet = replay_ready(9, &snapshot)?;
        let (generation, decoded) =
            match decode_success(decode_worker_message(&packet), "worker message")? {
                WorkerMessage::ReplayReady {
                    generation,
                    snapshot,
                } => (generation, snapshot),
                other => {
                    return Err(std::io::Error::other(format!(
                        "expected replay ready, received {other:?}"
                    ))
                    .into());
                }
            };
        assert_eq!(generation, 9);
        assert_eq!(decoded.source_path.as_str(), snapshot.source_path);
        assert_eq!(decoded.playback, snapshot.playback);
        assert_eq!(decoded.filters, filters);
        assert_eq!(decoded.filter_counts.as_ref(), Some(&counts));
        assert_eq!(decoded.activity_on.as_slice(), snapshot.activity_on);
        assert_eq!(decoded.activity_off.as_slice(), snapshot.activity_off);
        assert_eq!(decoded.activity_bins, 3);
        Ok(())
    }

    #[test]
    fn initial_configuration_packet_matches_display_request_wire_format()
    -> Result<(), Box<dyn std::error::Error>> {
        let visualization = VisualizationSettings {
            target_fps: 60,
            accumulation_ms: 80,
            ..VisualizationSettings::default()
        };
        let display = encode_display_request(9, 3, visualization)?;
        let initial = configuration_state_packet(&ConfigurationStatePacket {
            session_generation: 9,
            request_id: 3,
            outcome: ConfigurationOutcome::Initial,
            visualization,
            error: None,
        })?;
        assert_eq!(display, initial);
        let ControlMessage::Configuration(request) =
            decode_success(decode_control(&display), "display request")?
        else {
            return Err(std::io::Error::other("expected display configuration request").into());
        };
        assert_eq!(request.session_generation, 9);
        assert_eq!(request.request_id, 3);
        assert_eq!(request.visualization, visualization);
        assert!(request.runtime_state_unchanged);
        Ok(())
    }

    #[test]
    fn device_attachment_round_trips() -> Result<(), Box<dyn std::error::Error>> {
        let device = DeviceInfo {
            name: "Prophesee EVK4".to_owned(),
            serial: "fixture-serial".to_owned(),
            width: 1_280,
            height: 720,
        };
        let packet = session_ready(Some(&device), 0)?;
        assert_eq!(decode_device_attachment(&packet)?, device);
        let decoded = decode_success(decode_worker_message(&packet), "worker message")?;
        let WorkerMessage::Ready {
            source,
            device: decoded_device,
            ..
        } = decoded
        else {
            return Err(std::io::Error::other("expected ready worker message").into());
        };
        assert_eq!(source, wire::Source::Replay);
        assert_eq!(decoded_device, Some(device));
        assert!(matches!(
            decode_device_attachment(&session_ready(None, 0)?),
            Err(ReplayProtocolError::DeviceAttachmentDeviceMissing)
        ));
        let payload_error =
            session_error(DiagnosticCategory::Acquisition, "not a device attachment")?;
        assert!(matches!(
            decode_device_attachment(&payload_error),
            Err(ReplayProtocolError::DeviceAttachmentPayload)
        ));
        Ok(())
    }

    #[test]
    fn unsupported_control_payload_is_typed() -> Result<(), Box<dyn std::error::Error>> {
        let packet = session_ready(None, 0)?;
        let error = decode_failure(decode_control(&packet), "control payload")?;
        assert_eq!(error.category, DiagnosticCategory::Control);
        assert_eq!(error.category.as_str(), "control");
        assert!(!error.fatal);
        assert!(error.cause().is_none());
        assert!(error.message.contains("unsupported control payload"));
        Ok(())
    }

    #[test]
    fn typed_replay_commands_round_trip_through_the_wire() -> Result<(), Box<dyn std::error::Error>>
    {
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
            let packet = encode_replay_command(&command)?;
            assert_eq!(
                decode_success(decode_control(&packet), "typed replay command")?,
                ControlMessage::Replay(command)
            );
        }
        Ok(())
    }

    #[test]
    fn replay_protocol_replay_types_are_the_shared_event_filters_contract() {
        use std::any::TypeId;
        assert_eq!(
            TypeId::of::<PlaybackSelection>(),
            TypeId::of::<event_filters::replay::PlaybackSelection>()
        );
        assert_eq!(
            TypeId::of::<SensorTimeRange>(),
            TypeId::of::<event_filters::replay::SensorTimeRange>()
        );
        assert_eq!(
            TypeId::of::<PlaybackSelectionError>(),
            TypeId::of::<event_filters::replay::PlaybackSelectionError>()
        );
        assert_eq!(MIN_PLAYBACK_RATE, event_filters::replay::MIN_PLAYBACK_RATE);
        assert_eq!(MAX_PLAYBACK_RATE, event_filters::replay::MAX_PLAYBACK_RATE);
    }

    #[test]
    fn mismatched_replay_points_are_rejected() -> Result<(), Box<dyn std::error::Error>> {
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
        )?;
        let error = decode_failure(decode_worker_message(&packet), "mismatched points")?;
        assert_eq!(error.category, DiagnosticCategory::Protocol);
        assert!(error.fatal);
        assert!(error.cause().is_none());
        assert!(
            error
                .message
                .contains("mismatched replay in and out points")
        );
        Ok(())
    }

    #[test]
    fn replay_packets_decode_through_the_shared_codec() -> Result<(), Box<dyn std::error::Error>> {
        let ready = session_ready(
            Some(&DeviceInfo {
                name: "Prophesee EVK4".to_owned(),
                serial: "fixture-serial".to_owned(),
                width: 320,
                height: 240,
            }),
            0,
        )?;
        assert_eq!(
            capture_protocol_core::decode_size_prefixed(&ready, &mut 0)?,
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

        let error = session_error(DiagnosticCategory::Acquisition, &"x".repeat(9_000))?;
        let (category, message) = match capture_protocol_core::decode_size_prefixed(&error, &mut 0)?
        {
            CommonMessage::Error { category, message } => (category, message),
            other => {
                return Err(std::io::Error::other(format!(
                    "expected error packet, received {other:?}"
                ))
                .into());
            }
        };
        assert_eq!(category, "acquisition");
        assert_eq!(message.len(), 8_192);

        let finished = session_finished(42, 1.25, Some("stopped"))?;
        assert_eq!(
            capture_protocol_core::decode_size_prefixed(&finished, &mut 0)?,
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
            representative_window: None,
        })?;
        let decoded =
            match decode_success(decode_worker_message(&diagnostics), "diagnostics message")? {
                WorkerMessage::Diagnostics(decoded) => decoded,
                other => {
                    return Err(std::io::Error::other(format!(
                        "expected diagnostics message, received {other:?}"
                    ))
                    .into());
                }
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
        })?;
        let (sequence, pixels) =
            match decode_success(decode_worker_message(&frame), "frame message")? {
                WorkerMessage::Frame {
                    sequence, pixels, ..
                } => (sequence, pixels),
                other => {
                    return Err(std::io::Error::other(format!(
                        "expected frame message, received {other:?}"
                    ))
                    .into());
                }
            };
        assert_eq!(sequence, 1);
        assert_eq!(pixels, vec![1, 2]);
        Ok(())
    }

    #[test]
    fn exclusive_endpoint_two_to_the_64_round_trips_through_commands_and_snapshots()
    -> Result<(), Box<dyn std::error::Error>> {
        let exclusive_max = SENSOR_TIME_END_EXCLUSIVE_MAX;
        for operation in [
            ReplayOperation::SetOutPoint {
                end_us_exclusive: exclusive_max,
            },
            ReplayOperation::SetRange {
                start_us: u64::MAX - 1,
                end_us_exclusive: exclusive_max,
            },
            ReplayOperation::SelectRange {
                start_us: u64::MAX - 1,
                end_us_exclusive: exclusive_max,
            },
            ReplayOperation::ExportClip {
                start_us: u64::MAX - 1,
                end_us_exclusive: exclusive_max,
                clip_mode: wire::ClipExportMode::OriginalEvents,
                output_path: Some("/tmp/clip.mcap".to_owned()),
                filters: Vec::new(),
            },
        ] {
            let command = ReplayCommand {
                generation: 7,
                request_id: 11,
                source_generation: 7,
                input_path: Some("/recordings/source.mcap".to_owned()),
                operation,
            };
            let packet = encode_replay_command(&command)?;
            assert_eq!(
                decode_success(decode_control(&packet), "full u128 endpoint command")?,
                ControlMessage::Replay(command)
            );
        }

        let snapshot = ReplaySnapshot {
            source_path: "/recordings/source.mcap",
            start_us: 0,
            end_us_inclusive: u64::MAX,
            cursor_us: u64::MAX,
            playing: false,
            playback_loop: false,
            previous_step_target_us: None,
            next_step_target_us: None,
            width: 320,
            height: 240,
            rate: 1.0,
            playback: PlaybackSelection::Committed(SensorTimeRange::new(
                u64::MAX - 1,
                exclusive_max,
            )?),
            filters: &[],
            filters_bypassed: false,
            filter_counts: None,
            activity_on: &[],
            activity_off: &[],
        };
        let packet = replay_ready(9, &snapshot)?;
        let decoded = match decode_success(decode_worker_message(&packet), "decode ready")? {
            WorkerMessage::ReplayReady { snapshot, .. } => snapshot,
            other => {
                return Err(std::io::Error::other(format!(
                    "expected replay ready, received {other:?}"
                ))
                .into());
            }
        };
        assert_eq!(
            decoded.playback.out_point_us_exclusive(),
            Some(exclusive_max)
        );

        let out_only = ReplaySnapshot {
            playback_loop: true,
            playback: PlaybackSelection::OutPointExclusive {
                out_point_us_exclusive: exclusive_max,
            },
            ..snapshot
        };
        let packet = replay_ready(9, &out_only)?;
        let decoded = match decode_success(decode_worker_message(&packet), "decode ready")? {
            WorkerMessage::ReplayReady { snapshot, .. } => snapshot,
            other => {
                return Err(std::io::Error::other(format!(
                    "expected replay ready, received {other:?}"
                ))
                .into());
            }
        };
        assert_eq!(
            decoded.playback,
            PlaybackSelection::OutPointExclusive {
                out_point_us_exclusive: exclusive_max
            }
        );
        Ok(())
    }

    #[test]
    fn exclusive_endpoint_above_two_to_the_64_is_rejected() -> Result<(), Box<dyn std::error::Error>>
    {
        let invalid = SENSOR_TIME_END_EXCLUSIVE_MAX + 1;
        let command = ReplayCommand {
            generation: 7,
            request_id: 11,
            source_generation: 7,
            input_path: Some("/recordings/source.mcap".to_owned()),
            operation: ReplayOperation::SetOutPoint {
                end_us_exclusive: invalid,
            },
        };
        let packet = encode_replay_command(&command)?;
        let error = decode_failure(decode_control(&packet), "out-of-range endpoint")?;
        assert_eq!(error.category, DiagnosticCategory::ReplayAnalysis);
        assert!(!error.fatal);
        assert!(error.cause().is_none());
        assert_eq!(
            error.message,
            "sensor-time exclusive end exceeds the 2^64 boundary"
        );
        assert!(matches!(
            SensorTimeRange::new(0, invalid),
            Err(PlaybackSelectionError::EndExceedsSensorBoundary {
                end_us_exclusive,
            }) if end_us_exclusive == invalid
        ));
        let accepted = SensorTimeRange::new(u64::MAX, SENSOR_TIME_END_EXCLUSIVE_MAX)?;
        assert_eq!(accepted.end_us_exclusive, SENSOR_TIME_END_EXCLUSIVE_MAX);
        Ok(())
    }

    #[test]
    fn export_receipt_exclusive_max_round_trips_and_invalid_halves_reject()
    -> Result<(), Box<dyn std::error::Error>> {
        let receipt = ExportReceipt {
            input_path: "/recordings/source.mcap".to_owned(),
            input_device: 1,
            input_inode: 2,
            input_size_bytes: 3,
            input_modified_ns: 4,
            input_capture_id: None,
            output_path: "/recordings/clip.mcap".to_owned(),
            start_sensor_time_us: u64::MAX - 1,
            end_sensor_time_us_exclusive: SENSOR_TIME_END_EXCLUSIVE_MAX,
            clip_type: wire::ClipExportMode::OriginalEvents,
            events_written: 1,
            triggers_written: 0,
            decoded_sensor_bytes: 10,
            output_payload_bytes: 26,
            output_file_bytes: 100,
            applied_filters_json: "[]".to_owned(),
        };
        let packet = replay_export_result(
            7,
            11,
            wire::ReplayAnalysisOutcomeKind::Exported,
            None,
            Some(&receipt),
        )?;
        let decoded = match decode_success(decode_worker_message(&packet), "decode export result")?
        {
            WorkerMessage::ReplayResult {
                receipt: Some(decoded),
                ..
            } => decoded,
            other => {
                return Err(std::io::Error::other(format!(
                    "expected export receipt, received {other:?}"
                ))
                .into());
            }
        };
        assert_eq!(decoded, receipt);

        let invalid = ExportReceipt {
            end_sensor_time_us_exclusive: SENSOR_TIME_END_EXCLUSIVE_MAX + 1,
            ..receipt
        };
        match replay_export_result(
            7,
            11,
            wire::ReplayAnalysisOutcomeKind::Exported,
            None,
            Some(&invalid),
        ) {
            Err(ReplayProtocolError::SensorTimeBoundaryExceeded) => {}
            Err(other) => {
                return Err(std::io::Error::other(format!(
                    "unexpected export receipt error: {other}"
                ))
                .into());
            }
            Ok(_) => {
                return Err(std::io::Error::other(
                    "invalid export receipt exclusive endpoint must be rejected",
                )
                .into());
            }
        }
        Ok(())
    }

    #[test]
    fn worker_filter_chain_decode_preserves_typed_cause_at_boundary()
    -> Result<(), Box<dyn std::error::Error>> {
        let filters = (0..6)
            .map(|_| FilterSpec::Polarity {
                include_on: true,
                include_off: false,
            })
            .collect::<Vec<_>>();
        let snapshot = ReplaySnapshot {
            source_path: "/recordings/source.mcap",
            start_us: 0,
            end_us_inclusive: 1_000,
            cursor_us: 100,
            playing: false,
            playback_loop: false,
            previous_step_target_us: None,
            next_step_target_us: None,
            width: 320,
            height: 240,
            rate: 1.0,
            playback: PlaybackSelection::Committed(SensorTimeRange::new(0, 1_001)?),
            filters: &filters,
            filters_bypassed: false,
            filter_counts: None,
            activity_on: &[],
            activity_off: &[],
        };
        let packet = replay_ready(9, &snapshot)?;
        let error = decode_failure(
            decode_worker_message(&packet),
            "six filters exceed the chain bound",
        )?;
        assert_eq!(error.category, DiagnosticCategory::Protocol);
        assert!(error.fatal);
        assert_eq!(
            error.message,
            "replay snapshot filter chain exceeds five stages"
        );
        assert_eq!(
            error.cause(),
            Some(&DecodeErrorCause::ReplayFilter(
                replay_wire::ReplayFilterDecodeError::ChainTooLong
            ))
        );
        let source = std::error::Error::source(&error)
            .ok_or("filter chain decode failure must expose its typed source")?;
        assert_eq!(source.to_string(), error.message);
        let filter_error = source
            .downcast_ref::<replay_wire::ReplayFilterDecodeError>()
            .ok_or("filter chain decode source must be a typed ReplayFilterDecodeError")?;
        assert_eq!(
            *filter_error,
            replay_wire::ReplayFilterDecodeError::ChainTooLong
        );
        assert!(std::error::Error::source(filter_error).is_none());
        Ok(())
    }

    #[test]
    fn worker_receipt_decode_preserves_typed_source_at_boundary()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut builder = FlatBufferBuilder::new();
        let receipt = wire::ClipExportReceipt::create(
            &mut builder,
            &wire::ClipExportReceiptArgs {
                input_identity: None,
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
        let packet = finish_packet(
            &mut builder,
            wire::Payload::ReplayAnalysisResult,
            result.as_union_value(),
        )?;
        let error = decode_failure(
            decode_worker_message(&packet),
            "receipt without input identity",
        )?;
        assert_eq!(error.category, DiagnosticCategory::Protocol);
        assert!(error.fatal);
        assert_eq!(error.message, "clip receipt is missing its input identity");
        let source = std::error::Error::source(&error)
            .ok_or("receipt decode failure must expose its typed source")?;
        assert_eq!(source.to_string(), error.message);
        let receipt_error = source
            .downcast_ref::<replay_wire::ReplayReceiptDecodeError>()
            .ok_or("receipt decode source must be a typed ReplayReceiptDecodeError")?;
        assert_eq!(
            *receipt_error,
            replay_wire::ReplayReceiptDecodeError::InputIdentity
        );
        assert!(std::error::Error::source(receipt_error).is_none());
        Ok(())
    }

    #[test]
    fn replay_packet_rejection_preserves_protocol_source() -> Result<(), Box<dyn std::error::Error>>
    {
        let source_path = "a".repeat(capture_protocol_core::MAX_ENVELOPE_BYTES + 1);
        let snapshot = ReplaySnapshot {
            source_path: &source_path,
            start_us: 0,
            end_us_inclusive: 1,
            cursor_us: 0,
            playing: false,
            playback_loop: false,
            previous_step_target_us: None,
            next_step_target_us: None,
            width: 320,
            height: 240,
            rate: 1.0,
            playback: PlaybackSelection::Committed(SensorTimeRange::new(0, 2)?),
            filters: &[],
            filters_bypassed: false,
            filter_counts: None,
            activity_on: &[],
            activity_off: &[],
        };
        let error = match replay_ready(9, &snapshot) {
            Ok(_) => return Err("oversized replay snapshot packet must be rejected".into()),
            Err(error) => error,
        };
        assert!(matches!(&error, ReplayProtocolError::WireRejected { .. }));
        assert_eq!(
            error.to_string(),
            format!(
                "replay protocol packet was rejected: protocol packet: {}",
                capture_protocol_core::ProtocolError::TooLarge
            )
        );
        let source = std::error::Error::source(&error)
            .ok_or("packet rejection must expose its typed protocol source")?;
        assert_eq!(
            source.downcast_ref::<capture_protocol_core::ProtocolError>(),
            Some(&capture_protocol_core::ProtocolError::TooLarge)
        );
        Ok(())
    }
}
