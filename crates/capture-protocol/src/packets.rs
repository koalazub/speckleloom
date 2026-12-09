use flatbuffers::FlatBufferBuilder;

use crate::{CommandKind, ProtocolError, Source, wire};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceDescriptor {
    pub name: String,
    pub serial: String,
    pub width: u32,
    pub height: u32,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AcquisitionReport {
    pub sensor_clock_us: u64,
    pub total_events: u64,
    pub positive_events: u64,
    pub negative_events: u64,
    pub total_rate_hz: f64,
    pub positive_rate_hz: f64,
    pub negative_rate_hz: f64,
    pub backlog: u32,
    pub dropped_packets: u64,
    pub dropped_packets_available: bool,
    pub delivery_latency_ms: f64,
    pub driver_status_available: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RawEvidenceReport {
    pub phase: wire::RawEvidencePhase,
    pub path: Option<String>,
    pub bytes_written: u64,
    pub blocks_written: u64,
    pub blocks_admitted: u64,
    pub finalized: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DerivedMcapReport {
    pub phase: wire::DerivedMcapPhase,
    pub path: Option<String>,
    pub events_written: u64,
    pub triggers_written: u64,
    pub bytes_written: u64,
    pub queue_bytes: u64,
    pub queue_high_water_bytes: u64,
    pub live_failures: u64,
    pub admission_failures: u64,
    pub recovery_attempts: u32,
    pub derivation_elapsed_ms: u64,
    pub finalized: bool,
    pub error: Option<String>,
    pub piezo_samples_written: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PiezoReport {
    pub phase: wire::PiezoPhase,
    pub port: Option<String>,
    pub message: Option<String>,
    pub samples_received: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordingReport {
    pub phase: wire::RecordingPhase,
    pub path: Option<String>,
    pub bytes_written: u64,
    pub events_written: u64,
    pub triggers_written: u64,
    pub queue_bytes: u64,
    pub finalized: bool,
    pub error: Option<String>,
    pub outcome: wire::RecordingOutcome,
    pub raw_evidence: RawEvidenceReport,
    pub derived_mcap: DerivedMcapReport,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayAdjustmentReport {
    pub applied_accumulation_ms: u32,
    pub mode: wire::DisplayMode,
    pub preset: wire::DisplayPreset,
    pub reason: wire::DisplayAdjustmentReason,
    pub provenance: wire::DisplayAdjustmentProvenance,
    pub observed_batches: Option<u32>,
    pub median_events_per_us: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreviewReport {
    pub sequence: u64,
    pub fps: f64,
    pub accumulation_ms: u32,
    pub paused: bool,
    pub skipped_batches: u64,
    pub processing_ms: f64,
    pub display_adjustment: Option<DisplayAdjustmentReport>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisualizationReport {
    pub phase: wire::VisualizationPhase,
    pub sampled_events: u64,
    pub skipped_batches: u64,
    pub queue_bytes: u64,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiagnosticsReport {
    pub acquisition: AcquisitionReport,
    pub recording: RecordingReport,
    pub preview: PreviewReport,
    pub visualization: VisualizationReport,
    pub piezo: PiezoReport,
    pub session_generation: u64,
    pub diagnostic_sequence: u64,
}

pub fn encode_piezo_batch(
    batch: &native_stream_types::PiezoBatch,
) -> Result<Vec<u8>, ProtocolError> {
    if batch.samples.len() > crate::MAX_PIEZO_BATCH_SAMPLES {
        return Err(ProtocolError::InvalidPiezoBatch);
    }
    let mut previous: Option<native_stream_types::PiezoSample> = None;
    for sample in &batch.samples {
        if previous.is_some_and(|prior| {
            sample.device_us < prior.device_us || sample.host_mono_ns < prior.host_mono_ns
        }) {
            return Err(ProtocolError::InvalidPiezoBatch);
        }
        previous = Some(*sample);
    }
    let mut builder = FlatBufferBuilder::new();
    let samples = batch
        .samples
        .iter()
        .map(|sample| wire::PiezoSample::new(sample.device_us, sample.raw, sample.host_mono_ns))
        .collect::<Vec<_>>();
    let samples = builder.create_vector(&samples);
    let value = wire::PiezoBatch::create(
        &mut builder,
        &wire::PiezoBatchArgs {
            samples: Some(samples),
        },
    );
    crate::encode_packet_bounded(
        &mut builder,
        wire::Payload::PiezoBatch,
        value.as_union_value(),
    )
}

pub fn encode_device_list(devices: &[DeviceDescriptor]) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let devices = devices
        .iter()
        .map(|device| encode_device(&mut builder, device))
        .collect::<Vec<_>>();
    let devices = builder.create_vector(&devices);
    let list = wire::DeviceList::create(
        &mut builder,
        &wire::DeviceListArgs {
            devices: Some(devices),
        },
    );
    crate::encode_packet(
        &mut builder,
        wire::Payload::DeviceList,
        list.as_union_value(),
    )
}

pub fn encode_session_ready(
    source: Source,
    device: Option<&DeviceDescriptor>,
    sensor_clock_us: u64,
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let device = device.map(|device| encode_device(&mut builder, device));
    let ready = wire::SessionReady::create(
        &mut builder,
        &wire::SessionReadyArgs {
            source: source.wire_source(),
            device,
            sensor_clock_us,
        },
    );
    crate::encode_packet(
        &mut builder,
        wire::Payload::SessionReady,
        ready.as_union_value(),
    )
}

pub fn encode_session_error(category: &str, message: &str) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let category = builder.create_string(category);
    let message = builder.create_string(message);
    let error = wire::SessionError::create(
        &mut builder,
        &wire::SessionErrorArgs {
            category: Some(category),
            message: Some(message),
        },
    );
    crate::encode_packet(
        &mut builder,
        wire::Payload::SessionError,
        error.as_union_value(),
    )
}

pub fn encode_session_finished(
    total_events: u64,
    elapsed_seconds: f64,
    error: Option<&str>,
) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let error = error.map(|message| builder.create_string(message));
    let finished = wire::SessionFinished::create(
        &mut builder,
        &wire::SessionFinishedArgs {
            total_events,
            elapsed_seconds,
            error,
        },
    );
    crate::encode_packet(
        &mut builder,
        wire::Payload::SessionFinished,
        finished.as_union_value(),
    )
}

pub struct FramePacket<'a> {
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub sensor_clock_us: u64,
    pub pixels: &'a [u8],
}

pub fn encode_frame_packet(frame: &FramePacket<'_>) -> Result<Vec<u8>, ProtocolError> {
    crate::validate_frame_geometry(
        frame.width,
        frame.height,
        frame.sensor_width,
        frame.sensor_height,
        frame.pixels.len(),
    )?;
    crate::validate_frame_pixels(frame.pixels)?;
    let mut builder = FlatBufferBuilder::new();
    let pixels = builder.create_vector(frame.pixels);
    let value = wire::Frame::create(
        &mut builder,
        &wire::FrameArgs {
            sequence: frame.sequence,
            width: frame.width,
            height: frame.height,
            sensor_width: frame.sensor_width,
            sensor_height: frame.sensor_height,
            sensor_clock_us: frame.sensor_clock_us,
            pixels: Some(pixels),
        },
    );
    crate::encode_packet_bounded(&mut builder, wire::Payload::Frame, value.as_union_value())
}

pub fn encode_command(kind: CommandKind, path: &str, accumulation_ms: u32) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let path = if path.is_empty() {
        None
    } else {
        Some(builder.create_string(path))
    };
    let command = wire::Command::create(
        &mut builder,
        &wire::CommandArgs {
            kind: kind.wire_kind(),
            path,
            accumulation_ms,
            recording_context: None,
            baseline_generation: 0,
        },
    );
    crate::encode_packet(
        &mut builder,
        wire::Payload::Command,
        command.as_union_value(),
    )
}

pub fn encode_diagnostics(report: &DiagnosticsReport) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let acquisition = wire::AcquisitionDiagnostics::create(
        &mut builder,
        &wire::AcquisitionDiagnosticsArgs {
            sensor_clock_us: report.acquisition.sensor_clock_us,
            total_events: report.acquisition.total_events,
            positive_events: report.acquisition.positive_events,
            negative_events: report.acquisition.negative_events,
            total_rate_hz: report.acquisition.total_rate_hz,
            positive_rate_hz: report.acquisition.positive_rate_hz,
            negative_rate_hz: report.acquisition.negative_rate_hz,
            backlog: report.acquisition.backlog,
            dropped_packets: report.acquisition.dropped_packets,
            dropped_packets_available: report.acquisition.dropped_packets_available,
            delivery_latency_ms: report.acquisition.delivery_latency_ms,
            driver_status_available: report.acquisition.driver_status_available,
        },
    );
    let recording_path = report
        .recording
        .path
        .as_deref()
        .map(|path| builder.create_string(path));
    let recording_error = report
        .recording
        .error
        .as_deref()
        .map(|message| builder.create_string(message));
    let raw_path = report
        .recording
        .raw_evidence
        .path
        .as_deref()
        .map(|path| builder.create_string(path));
    let raw_error = report
        .recording
        .raw_evidence
        .error
        .as_deref()
        .map(|message| builder.create_string(message));
    let raw_evidence = wire::RawEvidenceDiagnostics::create(
        &mut builder,
        &wire::RawEvidenceDiagnosticsArgs {
            phase: report.recording.raw_evidence.phase,
            path: raw_path,
            bytes_written: report.recording.raw_evidence.bytes_written,
            blocks_written: report.recording.raw_evidence.blocks_written,
            blocks_admitted: report.recording.raw_evidence.blocks_admitted,
            finalized: report.recording.raw_evidence.finalized,
            error: raw_error,
        },
    );
    let derived_path = report
        .recording
        .derived_mcap
        .path
        .as_deref()
        .map(|path| builder.create_string(path));
    let derived_error = report
        .recording
        .derived_mcap
        .error
        .as_deref()
        .map(|message| builder.create_string(message));
    let derived_mcap = wire::DerivedMcapDiagnostics::create(
        &mut builder,
        &wire::DerivedMcapDiagnosticsArgs {
            phase: report.recording.derived_mcap.phase,
            path: derived_path,
            events_written: report.recording.derived_mcap.events_written,
            triggers_written: report.recording.derived_mcap.triggers_written,
            bytes_written: report.recording.derived_mcap.bytes_written,
            queue_bytes: report.recording.derived_mcap.queue_bytes,
            queue_high_water_bytes: report.recording.derived_mcap.queue_high_water_bytes,
            live_failures: report.recording.derived_mcap.live_failures,
            admission_failures: report.recording.derived_mcap.admission_failures,
            recovery_attempts: report.recording.derived_mcap.recovery_attempts,
            derivation_elapsed_ms: report.recording.derived_mcap.derivation_elapsed_ms,
            finalized: report.recording.derived_mcap.finalized,
            error: derived_error,
            piezo_samples_written: report.recording.derived_mcap.piezo_samples_written,
        },
    );
    let recording = wire::RecordingDiagnostics::create(
        &mut builder,
        &wire::RecordingDiagnosticsArgs {
            phase: report.recording.phase,
            path: recording_path,
            bytes_written: report.recording.bytes_written,
            events_written: report.recording.events_written,
            triggers_written: report.recording.triggers_written,
            queue_bytes: report.recording.queue_bytes,
            finalized: report.recording.finalized,
            error: recording_error,
            outcome: report.recording.outcome,
            raw_evidence: Some(raw_evidence),
            derived_mcap: Some(derived_mcap),
        },
    );
    let display_adjustment = report.preview.display_adjustment.as_ref().map(|value| {
        wire::DisplayAdjustmentDiagnostics::create(
            &mut builder,
            &wire::DisplayAdjustmentDiagnosticsArgs {
                applied_accumulation_ms: value.applied_accumulation_ms,
                mode: value.mode,
                preset: value.preset,
                reason: value.reason,
                provenance: value.provenance,
                observed_batches: value.observed_batches,
                median_events_per_us: value.median_events_per_us,
            },
        )
    });
    let preview = wire::PreviewDiagnostics::create(
        &mut builder,
        &wire::PreviewDiagnosticsArgs {
            sequence: report.preview.sequence,
            fps: report.preview.fps,
            accumulation_ms: report.preview.accumulation_ms,
            paused: report.preview.paused,
            skipped_batches: report.preview.skipped_batches,
            processing_ms: report.preview.processing_ms,
            display_adjustment,
        },
    );
    let visualization_error = report
        .visualization
        .error
        .as_deref()
        .map(|message| builder.create_string(message));
    let visualization = wire::VisualizationDiagnostics::create(
        &mut builder,
        &wire::VisualizationDiagnosticsArgs {
            phase: report.visualization.phase,
            sampled_events: report.visualization.sampled_events,
            skipped_batches: report.visualization.skipped_batches,
            queue_bytes: report.visualization.queue_bytes,
            error: visualization_error,
        },
    );
    let piezo_port = report
        .piezo
        .port
        .as_deref()
        .map(|port| builder.create_string(port));
    let piezo_message = report
        .piezo
        .message
        .as_deref()
        .map(|message| builder.create_string(message));
    let piezo = wire::PiezoReport::create(
        &mut builder,
        &wire::PiezoReportArgs {
            phase: report.piezo.phase,
            port: piezo_port,
            message: piezo_message,
            samples_received: report.piezo.samples_received,
        },
    );
    let diagnostics = wire::Diagnostics::create(
        &mut builder,
        &wire::DiagnosticsArgs {
            acquisition: Some(acquisition),
            recording: Some(recording),
            preview: Some(preview),
            visualization: Some(visualization),
            session_generation: report.session_generation,
            diagnostic_sequence: report.diagnostic_sequence,
            piezo: Some(piezo),
        },
    );
    crate::encode_packet(
        &mut builder,
        wire::Payload::Diagnostics,
        diagnostics.as_union_value(),
    )
}

pub fn bounded_text(value: &str, limit: usize) -> String {
    let mut length = value.len().min(limit);
    while !value.is_char_boundary(length) {
        length -= 1;
    }
    value[..length].to_owned()
}

fn encode_device<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    device: &DeviceDescriptor,
) -> flatbuffers::WIPOffset<wire::Device<'a>> {
    let name = builder.create_string(&device.name);
    let serial = builder.create_string(&device.serial);
    let error = device
        .error
        .as_deref()
        .map(|message| builder.create_string(message));
    wire::Device::create(
        builder,
        &wire::DeviceArgs {
            name: Some(name),
            serial: Some(serial),
            width: device.width,
            height: device.height,
            error,
        },
    )
}
